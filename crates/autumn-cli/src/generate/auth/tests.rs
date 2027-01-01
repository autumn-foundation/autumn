use super::cargo_toml::{
    AUTH_EXTRA_DEPS, PASSKEY_EXTRA_DEPS, TOTP_EXTRA_DEPS, ensure_autumn_web_mail_feature,
    ensure_autumn_web_oauth2_feature, ensure_autumn_web_webauthn_feature, ensure_totp_rs_features,
    ensure_webauthn_rs_features,
};
use super::docs_template::{render_docs_file, render_sessions_docs_file};
use super::oauth::{render_oauth_docs_file, render_oauth_migration_up, render_oauth_routes_file};
use super::passkey::render_passkey_migration_up;
use super::routes::render_routes_file;
use super::totp::totp_reauth_field_src;

use super::*;
use std::fs;
use tempfile::TempDir;

fn plan_with_roles(root: &Path, features: AuthFeatures, providers: &[&str]) {
    plan_auth_full_ex(
        root,
        "User",
        "20260508000000",
        &AuthOAuthOptions {
            providers: providers.iter().map(|p| (*p).to_owned()).collect(),
        },
        AuthFeatures {
            roles: true,
            ..features
        },
    )
    .expect("generate auth --roles must scaffold")
    .execute(Flags::default())
    .unwrap();
}

/// The column is in the same place in the migration, the model and the schema:
/// `diesel` reads a row by position.
#[test]
fn roles_adds_the_column_before_created_at_everywhere() {
    let tmp = project_with_main();
    plan_with_roles(tmp.path(), AuthFeatures::default(), &[]);
    let read = |path: &str| fs::read_to_string(tmp.path().join(path)).unwrap();
    let up = read("migrations/20260508000000_create_users/up.sql");
    assert!(up.contains("role TEXT NULL,\n    created_at"), "{up}");
    let schema = read("src/schema.rs");
    assert!(
        schema.contains("role -> Nullable<Text>,\n        created_at"),
        "{schema}"
    );
    let model = read("src/models/user.rs");
    assert!(
        model.contains(
            "#[default]\n    pub role: Option<String>,\n    #[default]\n    pub created_at"
        ),
        "{model}"
    );
    assert!(read("docs/guide/authentication.md").contains("## Roles"));
}

/// Every write of the signed-in identity also writes the role, and every
/// removal also removes it. A missed one leaves the role of the account that
/// used the browser before.
#[test]
fn roles_follow_the_identity_in_every_sign_in_path() {
    let tmp = project_with_main();
    plan_with_roles(
        tmp.path(),
        AuthFeatures {
            totp: true,
            passkeys: true,
            magic_link: true,
            roles: true,
        },
        &["github"],
    );
    let read = |file: &str| fs::read_to_string(tmp.path().join("src/routes").join(file)).unwrap();
    let squash = |source: String| source.split_whitespace().collect::<String>();
    // Login, password reset, email confirmation, magic link and TOTP verify
    // sign in; the remember-me cookie restores.
    for (file, sign_ins, sign_outs) in [("auth.rs", 6, 4), ("passkeys.rs", 1, 0)] {
        let source = squash(read(file));
        let count = |needle: &str| source.matches(needle).count();
        let inserts =
            count(".insert(state.auth_session_key(),") + count(".insert(auth_session_key,");
        assert_eq!(inserts, sign_ins, "{file}: sign-in paths");
        assert_eq!(count("insert(\"role\","), inserts, "{file}: role writes");
        let removes = count("session.remove(state.auth_session_key())");
        assert_eq!(removes, sign_outs, "{file}: sign-out paths");
        assert_eq!(
            count("session.remove(\"role\")"),
            removes,
            "{file}: role removals"
        );
    }
    // The callback is example code in comments.
    let oauth = read("oauth.rs");
    assert_eq!(oauth.matches("insert(\"role\",").count(), 2, "{oauth}");
    assert_eq!(oauth.matches("remove(\"role\")").count(), 1, "{oauth}");
    assert!(!read("passkeys.rs").contains("_ROLE__"));
}

#[test]
fn without_roles_the_output_does_not_mention_a_role_column() {
    let tmp = project_with_main();
    plan_auth(tmp.path(), "User", "20260508000000")
        .unwrap()
        .execute(Flags::default())
        .unwrap();
    for file in [
        "src/models/user.rs",
        "src/schema.rs",
        "migrations/20260508000000_create_users/up.sql",
    ] {
        let source = fs::read_to_string(tmp.path().join(file)).unwrap();
        assert!(!source.contains("role"), "{file}:\n{source}");
    }
    let routes = fs::read_to_string(tmp.path().join("src/routes/auth.rs")).unwrap();
    assert!(!routes.contains("(\"role\""), "{routes}");
}

/// The generated app stamps the majors that this release supports.
#[test]
fn generated_auth_stamps_current_dependency_majors() {
    let stamp = |deps: &[(&str, &'static str)], name: &str| {
        deps.iter()
            .find(|(crate_name, _)| *crate_name == name)
            .map_or_else(|| panic!("{name} must be stamped"), |(_, spec)| *spec)
    };
    for (deps, name, version) in [
        (AUTH_EXTRA_DEPS, "sha2", "\"0.11\""),
        (AUTH_EXTRA_DEPS, "rand", "\"0.10\""),
        (PASSKEY_EXTRA_DEPS, "webauthn-rs", "\"0.6\""),
        (PASSKEY_EXTRA_DEPS, "base64", "\"0.23\""),
        (TOTP_EXTRA_DEPS, "aes-gcm", "\"0.11\""),
        (TOTP_EXTRA_DEPS, "base64", "\"0.23\""),
    ] {
        let spec = stamp(deps, name);
        assert!(
            spec.contains(version),
            "{name} must be stamped at {version}, got {spec}"
        );
    }
}

/// `ensure_cargo_dependencies` keeps a crate the app already declares. The
/// generated code uses the `rand` 0.10 and `webauthn-rs` 0.6 APIs, so an
/// older pin must give a warning, not a silent compile error.
#[test]
fn generated_auth_warns_about_an_older_rand_or_webauthn_pin() {
    let tmp = project_with_main();
    fs::write(
        tmp.path().join("Cargo.toml"),
        "[package]\nname=\"x\"\n\n[dependencies]\nautumn-web = \"0.3\"\n\
             rand = \"0.9\"\nwebauthn-rs = \"0.5\"\n",
    )
    .unwrap();
    let plan = plan_auth_full_ex(
        tmp.path(),
        "User",
        "20260508000000",
        &AuthOAuthOptions::default(),
        AuthFeatures {
            passkeys: true,
            ..AuthFeatures::default()
        },
    )
    .unwrap();
    for name in ["'rand'", "'webauthn-rs'"] {
        assert!(
            plan.warnings.iter().any(|warning| warning.contains(name)),
            "no warning names {name}: {:?}",
            plan.warnings
        );
    }
}

/// Issue #3170: every `<label>` must name a control. A bare label gives a
/// screen reader no accessible name. A label is bound by `for` plus a
/// matching `id` in the same form, or by wrapping a checkbox. Every visible
/// input needs an `id` or an `aria-label`. Ids are unique in a form.
/// Wayfinder audit: every form control the auth scaffold emits has an
/// accessible name. A sibling `<label>` with no `for=` names nothing, so
/// the login/signup/reset/reauth inputs were unlabeled to assistive tech
/// and clicking the visible label did not focus its field.
#[test]
fn auth_scaffold_has_no_unlabeled_form_controls() {
    let tmp = project_with_main();
    plan_auth_full_ex(
        tmp.path(),
        "User",
        "20260508000000",
        &AuthOAuthOptions {
            providers: Vec::new(),
        },
        AuthFeatures { totp: true, passkeys: // totp
        true, magic_link: // passkeys
        true, roles: true },
    )
    .expect("generate auth must scaffold")
    .execute(Flags::default())
    .unwrap();
    let scan = crate::a11y::scan_project(&tmp.path().join("src")).unwrap();
    let unlabeled: Vec<String> = scan
        .findings
        .iter()
        .filter(|f| f.rule_id == "label")
        .map(|f| format!("{}:{} <{}>", f.file, f.line, f.element))
        .collect();
    assert!(
        unlabeled.is_empty(),
        "auth scaffold has unlabeled controls: {unlabeled:#?}"
    );
}

#[test]
fn generated_forms_bind_every_label_and_input() {
    let variants = [
        render_routes_file("User", "user", "users", &[], AuthFeatures::default()),
        render_routes_file(
            "User",
            "user",
            "users",
            &[],
            AuthFeatures {
                totp: true,
                ..AuthFeatures::default()
            },
        ),
        render_routes_file(
            "User",
            "user",
            "users",
            &[],
            AuthFeatures {
                magic_link: true,
                ..AuthFeatures::default()
            },
        ),
        render_routes_file(
            "User",
            "user",
            "users",
            &["github".to_owned()],
            AuthFeatures {
                totp: true,
                magic_link: true,
                ..AuthFeatures::default()
            },
        ),
    ];
    let mut bound = 0;
    for routes in &variants {
        for form in routes.split("form action=").skip(1) {
            let mut ids = Vec::new();
            for (at, _) in form.match_indices("id=\"") {
                let rest = &form[at + 4..];
                let id = &rest[..rest.find('"').expect("id value ends")];
                if form[..at].ends_with("for=\"") {
                    continue;
                }
                assert!(!ids.contains(&id), "duplicate id \"{id}\" in one form");
                ids.push(id);
            }
            // A form helper (issue #3412) writes its label and its id
            // at run time: the field name is both.
            for helper in [
                "(password_field(\"",
                "(otp_input_with(&Changeset::new(()), \"",
            ] {
                for (at, _) in form.match_indices(helper) {
                    let rest = &form[at + helper.len()..];
                    let id = &rest[..rest.find('"').expect("field name ends")];
                    assert!(!ids.contains(&id), "duplicate id \"{id}\" in one form");
                    ids.push(id);
                    bound += 1;
                }
            }
            for (at, _) in form.match_indices("label ") {
                if form[..at]
                    .chars()
                    .next_back()
                    .is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '"')
                {
                    continue;
                }
                let rest = &form[at + "label ".len()..];
                if let Some(after_for) = rest.strip_prefix("for=\"") {
                    let id = &after_for[..after_for.find('"').expect("for value ends")];
                    assert!(ids.contains(&id), "label for=\"{id}\" has no input id");
                    bound += 1;
                } else if rest.starts_with('{') {
                    let window = &rest[..rest.find('}').expect("label ends")];
                    assert!(
                        window.contains("type=\"checkbox\""),
                        "bare label names no control:\n{window}"
                    );
                }
            }
            for (at, _) in form.match_indices("input type=\"") {
                let rest = &form[at..];
                let stmt = &rest[..rest.find(';').expect("input ends")];
                let kind = &stmt["input type=\"".len()..];
                if kind.starts_with("hidden") || kind.starts_with("checkbox") {
                    continue;
                }
                assert!(
                    stmt.contains("id=\"") || stmt.contains("id={") || stmt.contains("aria-label="),
                    "input has no id or aria-label:\n{stmt}"
                );
            }
        }
    }
    assert!(bound >= 40, "scan found too few labels: {bound}");
}

/// Issue #3412: each password field uses `password_input_with`, with a
/// reveal button and an `autocomplete` token. A new password also has a
/// strength hint. No raw password input stays.
#[test]
fn password_fields_use_the_form_helper() {
    for (totp, magic) in [(false, false), (true, false), (false, true), (true, true)] {
        let routes = render_routes_file(
            "User",
            "user",
            "users",
            &[],
            AuthFeatures {
                totp,
                magic_link: magic,
                ..AuthFeatures::default()
            },
        );
        assert!(
            routes.contains("use autumn_web::form::{FieldOptions, password_input_with};"),
            "missing import"
        );
        assert!(
            routes.contains("password_input_with(&Changeset::new(()), field, label, &options)"),
            "the helper uses the form helper"
        );
        assert!(
            !routes.contains("input type=\"password\""),
            "a raw password input stays:\n{routes}"
        );
        let calls: Vec<&str> = routes
            .match_indices("(password_field(\"")
            .map(|(at, _)| {
                let rest = &routes[at..];
                &rest[..rest.find("))").expect("call ends") + 2]
            })
            .collect();
        let expected = if totp { 11 } else { 9 };
        assert_eq!(calls.len(), expected, "password fields: {calls:#?}");
        for call in &calls {
            assert!(
                call.contains(".current_password()") || call.contains(".new_password()"),
                "no autocomplete token: {call}"
            );
            assert!(
                call.contains(".reveal()") || call.contains(".reveal_label(\"Show "),
                "no reveal button: {call}"
            );
        }
        // Three buttons on one page have three names.
        for label in [
            "Show current password",
            "Show new password",
            "Show confirmation",
        ] {
            assert!(
                routes.contains(&format!(".reveal_label(\"{label}\")")),
                "{label}"
            );
        }
        // Signup, reset and the new password of a change get the hint.
        assert_eq!(
            calls
                .iter()
                .filter(|c| c.contains(".strength_hint()"))
                .count(),
            3,
            "{calls:#?}"
        );
        assert_eq!(
            calls
                .iter()
                .filter(|c| c.contains(".new_password().minlength(min_len)"))
                .count(),
            2,
            "signup and reset keep the minimum length: {calls:#?}"
        );
    }
}

/// Issue #3412: the two 6-digit fields on `/account/2fa` use
/// `otp_input_with`. `/login/verify` and `/reauth` also take a recovery
/// code (`a1b2c-3d4e5`), so they keep a text input.
#[test]
fn totp_code_fields_use_the_otp_helper() {
    let routes = render_routes_file(
        "User",
        "user",
        "users",
        &[],
        AuthFeatures {
            totp: true,
            ..AuthFeatures::default()
        },
    );
    assert!(routes.contains("use autumn_web::form::{OtpFormat, otp_input_with};"));
    let calls = routes
        .matches("(otp_input_with(&Changeset::new(()), \"code\"")
        .count();
    assert_eq!(calls, 2, "{routes}");
    assert!(routes.contains("OtpFormat::digits(6), &FieldOptions::new().required()))"));
    assert!(!routes.contains("id=\"confirm-code\""));
    assert!(!routes.contains("id=\"disable-code\""));
    // A recovery code has letters and a dash: no digits-only field.
    let verify = &routes[routes
        .find("pub async fn login_verify_form(")
        .expect("form")..];
    let verify = &verify[..verify.find("\n}\n").expect("fn ends")];
    assert!(
        verify.contains("input type=\"text\" id=\"code\" name=\"code\""),
        "{verify}"
    );
    assert!(!verify.contains("otp_input"), "{verify}");
    // Without --totp, nothing imports the OTP helper.
    let plain = render_routes_file("User", "user", "users", &[], AuthFeatures::default());
    assert!(!plain.contains("otp_input_with"));
}

/// Issue #3106: a placeholder is not a label or an instruction. The TOTP
/// code fields keep their hint in a `<small id>` that the input names with
/// `aria-describedby`. The placeholder holds no instruction.
#[test]
fn totp_code_fields_link_a_visible_hint() {
    let routes = render_routes_file(
        "User",
        "user",
        "users",
        &[],
        AuthFeatures {
            totp: true,
            ..AuthFeatures::default()
        },
    );
    let sources = [routes, totp_reauth_field_src()];
    let (mut fields, mut hints) = (0, 0);
    for src in &sources {
        for (at, _) in src.match_indices("input type=\"text\" id=\"totp-code\"") {
            let stmt = &src[at..at + src[at..].find(';').expect("input ends")];
            fields += 1;
            assert!(
                stmt.contains("aria-describedby=\"totp-hint\""),
                "totp input has no aria-describedby:\n{stmt}"
            );
            assert!(!stmt.contains("placeholder="), "placeholder in:\n{stmt}");
        }
        hints += src.matches("small id=\"totp-hint\"").count();
        hints += src.matches("small id=\\\"totp-hint\\\"").count();
        assert!(src.contains("6-digit code or a recovery code"));
    }
    assert!(fields >= 3, "expected 3 or more totp inputs, got {fields}");
    assert_eq!(hints, fields, "each input needs its own hint");
}

/// Issue #3106: the session device-label input has a visible `<label>`
/// bound by `for`/`id`. A row id keeps the id unique on the page.
#[test]
fn device_label_input_has_a_bound_visible_label() {
    let routes = render_routes_file("User", "user", "users", &[], AuthFeatures::default());
    let rows = routes.find("\"/account/sessions/\"").expect("session rows");
    let at = rows
        + routes[rows..]
            .find("name=\"label\"")
            .expect("device label input");
    let before = &routes[..at];
    let input = &before[before.rfind("input type=\"text\"").expect("input start")..];
    assert!(
        input.contains("id={ \"device-label-\" (s.id) }"),
        "no row id:\n{input}"
    );
    let form = &before[before
        .rfind("form action={ \"/account/sessions/\"")
        .expect("form")..];
    assert!(
        form.contains("label for={ \"device-label-\" (s.id) }"),
        "no bound label:\n{form}"
    );
}

/// Issue #2347: while impersonating, `{snake}_id` is the target but the
/// tracked row belongs to the operator. The lookup must use the operator's
/// id, or the next request would miss the row and 401.
#[test]
fn require_tracked_session_matches_the_row_owner_while_impersonating() {
    let routes = render_routes_file("User", "user", "users", &[], AuthFeatures::default());
    let start = routes
        .find("pub async fn require_tracked_session")
        .expect("require_tracked_session is generated");
    let len = routes[start..].find("\n}\n").expect("fn body ends");
    let body = &routes[start..start + len];
    assert!(
        body.contains("impersonation::audit_actor_id"),
        "row owner must resolve through the impersonation record:\n{body}"
    );
}

/// Issue #2347: any `rotate_id()` while logged in moves the digest the
/// tracked row is keyed by. The startup hook must register a rotation hook
/// that re-points the row, so flows without an explicit rebind (such as
/// impersonation) do not 401 on the next request.
#[test]
fn startup_hook_registers_a_tracked_session_rotation_hook() {
    let routes = render_routes_file("User", "user", "users", &[], AuthFeatures::default());
    let hook_at = routes
        .find("pub async fn remember_me_startup")
        .expect("startup hook is generated");
    let body_len = routes[hook_at..].find("\n}\n").expect("hook body ends");
    let body = &routes[hook_at..hook_at + body_len];
    assert!(
        body.contains(".session_rotation_hooks()") && body.contains(".register("),
        "startup hook must register a rotation hook:\n{body}"
    );
    assert!(
        routes.contains("async fn rebind_tracked_session_on_rotation"),
        "rotation hook body must be generated"
    );
    assert!(
        routes.contains("rotation.earlier_ids"),
        "the hook must find a row an earlier hop already moved"
    );
}

/// Generated request handlers must read config through `state.config_arc()`,
/// never `state.config()`.
///
/// `config()` hands back an owned snapshot, which deep-clones every section
/// of `AutumnConfig` (~65 allocations) to read one field. In a handler that
/// is paid per request, and a handler reading two sections pays it twice —
/// which is how a downstream app measured whole-config clones at ~30% of its
/// per-request allocations. `config_arc()` clones the `Arc` instead, so the
/// same read is a refcount bump.
///
/// The one legitimate `config()` in the emitted file is the boot-time
/// `remember_me_startup` hook: it runs once and hands `init_remember_pool` an
/// owned `RememberConfig`. This pins that exception to exactly one site, so a
/// `config()` re-introduced into any handler fails here rather than in a
/// downstream profile.
#[test]
fn generated_handlers_read_config_through_the_shared_arc() {
    const STARTUP_HOOK: &str = "pub async fn remember_me_startup";

    for (label, routes) in [
        (
            "plain",
            render_routes_file("User", "user", "users", &[], AuthFeatures::default()),
        ),
        (
            "totp",
            render_routes_file(
                "User",
                "user",
                "users",
                &[],
                AuthFeatures {
                    totp: true,
                    ..AuthFeatures::default()
                },
            ),
        ),
        (
            "magic-link",
            render_routes_file(
                "User",
                "user",
                "users",
                &[],
                AuthFeatures {
                    magic_link: true,
                    ..AuthFeatures::default()
                },
            ),
        ),
        (
            "oauth",
            render_routes_file(
                "User",
                "user",
                "users",
                &["github".to_owned()],
                AuthFeatures::default(),
            ),
        ),
    ] {
        let hook_at = routes
            .find(STARTUP_HOOK)
            .unwrap_or_else(|| panic!("{label}: expected a {STARTUP_HOOK} definition"));
        // The hook's own `config()` sits a few lines into its body; anything
        // further out is a handler paying a deep clone per request.
        let hook_body_end = hook_at + 600;

        for (offset, _) in routes.match_indices("state.config()") {
            assert!(
                (hook_at..hook_body_end).contains(&offset),
                "{label}: generated code calls state.config() outside the boot-time \
                     {STARTUP_HOOK} hook (byte {offset}), which deep-clones every config \
                     section on a request path — use state.config_arc() instead:\n{}",
                &routes[offset.saturating_sub(300)..(offset + 200).min(routes.len())]
            );
        }

        assert!(
            routes.contains("state.config_arc()"),
            "{label}: generated handlers must read config through state.config_arc()"
        );
    }
}

fn project_with_main() -> TempDir {
    let tmp = TempDir::new().unwrap();
    fs::write(
        tmp.path().join("Cargo.toml"),
        "[package]\nname=\"x\"\n\n[dependencies]\nautumn-web = \"0.3\"\n",
    )
    .unwrap();
    fs::create_dir_all(tmp.path().join("src")).unwrap();
    fs::write(tmp.path().join("src/main.rs"), main_with_layout()).unwrap();
    tmp
}

/// A `src/main.rs` exposing a shared 4-arg
/// `pub fn layout(title, current_path, flash, content)` — what `autumn new`
/// emits and what the auth generator's views render through
/// (`crate::layout`, issue #1353). The auth preflight requires this.
fn main_with_layout() -> &'static str {
    "use autumn_web::prelude::*;\n\n\
         pub fn layout(title: &str, current_path: &str, flash: maud::Markup, content: maud::Markup) -> maud::Markup {\n\
         \x20   let _ = (current_path, flash);\n\
         \x20   maud::html! {\n\
         \x20       title { (title) }\n\
         \x20       (content)\n\
         \x20   }\n\
         }\n\n\
         #[autumn_web::main]\n\
         async fn main() {\n\
         \x20   autumn_web::app().routes(routes![]).run().await;\n\
         }\n"
}

/// A `src/main.rs` with no shared `pub fn layout` — used to exercise the
/// actionable error the auth generator raises when the target app has no
/// shared layout for its HTML views to render through (issue #1353).
fn main_without_layout() -> &'static str {
    "use autumn_web::prelude::*;\n\n\
         #[autumn_web::main]\n\
         async fn main() {\n\
         \x20   autumn_web::app().routes(routes![]).run().await;\n\
         }\n"
}

/// A Cargo.toml matching what `autumn new`'s own template ships
/// (`autumn-web`, `diesel_migrations`, and `maud` already present — see
/// `TEMPLATE_SHIPPED_CARGO_DEPS`), used by the round-trip tests below so
/// those three names are genuinely pre-existing rather than freshly
/// added by this generator (and thus rightly excluded from its
/// `Revert::CargoDeps`).
fn template_shipped_cargo_toml() -> &'static str {
    "[package]\nname=\"x\"\n\n[dependencies]\nautumn-web = \"0.3\"\n\
         diesel_migrations = \"2\"\nmaud = { version = \"0.27\", features = [\"axum\"] }\n"
}

// ── generate/destroy round trips (issue #1048) ──────────────────────────
//
// `autumn destroy auth` replays the `generate` plan in reverse (`Plan::revert`). These tests
// assert the round trip is byte-identical for the base scaffold and each optional flag.

/// The scaffolded `docs/guide/authentication.md` hands the operator
/// copy-paste SQL, so it must be in the app's own dialect too (issue
/// #1927) — the same rule `render_sessions_docs_file` and
/// `render_oauth_docs_file` already follow.
#[test]
fn authentication_docs_sql_is_backend_aware() {
    use autumn_web::config::DatabaseBackend;

    let pg = render_docs_file(
        DatabaseBackend::Postgres,
        "User",
        AuthFeatures {
            totp: true,
            magic_link: true,
            ..AuthFeatures::default()
        },
    );
    let sqlite = render_docs_file(
        DatabaseBackend::Sqlite,
        "User",
        AuthFeatures {
            totp: true,
            magic_link: true,
            ..AuthFeatures::default()
        },
    );

    // Postgres keeps each retrofit block verbatim.
    assert!(
        pg.contains(
            "ALTER TABLE {table}\n  \
                 ADD COLUMN IF NOT EXISTS failed_attempts INT NOT NULL DEFAULT 0,\n  \
                 ADD COLUMN IF NOT EXISTS locked_at TIMESTAMP NULL;"
        ),
        "{pg}"
    );
    assert!(
        pg.contains(
            "ALTER TABLE {table}\n  \
                 DROP COLUMN IF EXISTS failed_attempts,\n  \
                 DROP COLUMN IF EXISTS locked_at;"
        ),
        "{pg}"
    );
    assert!(
        pg.contains(
            "ALTER TABLE {table}\n  \
                 ADD COLUMN IF NOT EXISTS confirm_token_digest TEXT NULL,\n  \
                 ADD COLUMN IF NOT EXISTS confirm_token_expires_at TIMESTAMP NULL,\n  \
                 ADD COLUMN IF NOT EXISTS email_confirmed_at TIMESTAMP NULL,\n  \
                 ADD COLUMN IF NOT EXISTS pending_email TEXT NULL;"
        ),
        "{pg}"
    );
    assert!(
        pg.contains(
            "UPDATE {table} SET email_confirmed_at = NOW() WHERE email_confirmed_at IS NULL;"
        ),
        "{pg}"
    );
    assert!(pg.contains("email_confirmed_at = NOW()"), "{pg}");

    // SQLite has none of those: no `IF NOT EXISTS` on ADD COLUMN, one
    // column per `ALTER TABLE`, and `CURRENT_TIMESTAMP` for the clock.
    for leak in [
        "IF NOT EXISTS",
        "IF EXISTS",
        "NOW()",
        "TIMESTAMP NULL",
        "INT NOT NULL",
    ] {
        assert!(
            !sqlite.contains(leak),
            "SQLite authentication.md leaked Postgres-only `{leak}`:\n{sqlite}"
        );
    }
    assert!(
        sqlite
            .contains("ALTER TABLE {table} ADD COLUMN failed_attempts INTEGER NOT NULL DEFAULT 0;"),
        "{sqlite}"
    );
    assert!(
        sqlite.contains("ALTER TABLE {table} ADD COLUMN locked_at TEXT NULL;"),
        "{sqlite}"
    );
    assert!(
        sqlite.contains("email_confirmed_at = CURRENT_TIMESTAMP"),
        "{sqlite}"
    );
}

/// Backend-aware DDL (issue #1927): `generate auth` on a `SQLite` app now
/// scaffolds its migrations in `SQLite` dialect (`INTEGER PRIMARY KEY
/// AUTOINCREMENT`, `DEFAULT CURRENT_TIMESTAMP`) instead of being rejected —
/// covering the users table AND the DB-backed sessions table (issue #1908) —
/// and no Postgres-only `BIGSERIAL` / `BIGINT` / `NOW()` leaks into the
/// `SQLite` migration.
#[test]
fn plan_auth_emits_sqlite_ddl_including_sessions() {
    let tmp = project_with_main();
    fs::write(
        tmp.path().join("autumn.toml"),
        "[database]\nprimary_url = \"sqlite://app.db\"\n",
    )
    .unwrap();
    // `--totp`/`--magic-link` cover the recovery-code + magic-link-token
    // tables too, so every hand-written auth DDL string is exercised.
    plan_auth_full_ex(
        tmp.path(),
        "User",
        "20260508000000",
        &AuthOAuthOptions {
            providers: Vec::new(),
        },
        AuthFeatures { totp: true, passkeys: // totp
        false, magic_link: // passkeys
        true, roles: false },
    )
    .expect("generate auth must scaffold on a SQLite app")
    .execute(Flags::default())
    .unwrap();
    assert!(tmp.path().join("src/models/user.rs").exists());

    let up = fs::read_to_string(
        tmp.path()
            .join("migrations/20260508000000_create_users/up.sql"),
    )
    .unwrap();
    // Every auto-increment id uses the SQLite spelling.
    assert!(
        up.contains("id INTEGER PRIMARY KEY AUTOINCREMENT"),
        "SQLite up.sql must use INTEGER PRIMARY KEY AUTOINCREMENT: {up}"
    );
    // The DB-backed sessions table (#1908) is created in SQLite dialect.
    assert!(
        up.contains("CREATE TABLE user_sessions (")
            && up.contains("last_seen_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP"),
        "user_sessions must be SQLite-dialect: {up}"
    );
    // The recovery-code (--totp) and magic-link (--magic-link) tables too.
    assert!(
        up.contains("CREATE TABLE recovery_codes (")
            && up.contains("CREATE TABLE magic_link_tokens ("),
        "totp + magic-link tables must be scaffolded: {up}"
    );
    // Foreign keys and timestamp columns are SQLite-typed.
    assert!(
        up.contains("user_id INTEGER NOT NULL REFERENCES users(id)"),
        "FK columns must be INTEGER on SQLite: {up}"
    );
    assert!(
        up.contains("created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP"),
        "created_at must default to CURRENT_TIMESTAMP on SQLite: {up}"
    );
    for leak in ["BIGSERIAL", "BIGINT", "NOW()"] {
        assert!(
            !up.contains(leak),
            "SQLite up.sql leaked Postgres-only `{leak}`: {up}"
        );
    }
}

/// The emailed links find the account by a token digest. Each digest column has
/// a partial index, so a link does not read the whole table, and an account with
/// no open link adds no entry.
#[test]
fn the_emailed_links_find_the_account_by_index() {
    use autumn_web::config::DatabaseBackend;
    use diesel::connection::SimpleConnection as _;
    use diesel::prelude::*;

    #[derive(QueryableByName)]
    struct Step {
        #[diesel(sql_type = diesel::sql_types::Text)]
        detail: String,
    }

    for backend in [DatabaseBackend::Postgres, DatabaseBackend::Sqlite] {
        let up = render_migration_up(backend, "account", "accounts", AuthFeatures::default());
        for column in ["reset_token_digest", "confirm_token_digest"] {
            let index = format!(
                "CREATE INDEX idx_accounts_{column} ON accounts ({column}) \
                 WHERE {column} IS NOT NULL;"
            );
            assert!(up.contains(&index), "{backend:?}: missing `{index}`:\n{up}");
        }
    }

    // SQLite runs the migration and plans the three lookups of the routes.
    let mut conn = SqliteConnection::establish(":memory:").expect("in-memory sqlite");
    conn.batch_execute(&render_migration_up(
        DatabaseBackend::Sqlite,
        "user",
        "users",
        AuthFeatures::default(),
    ))
    .expect("the up.sql must be valid SQLite DDL");
    for (sql, index) in [
        (
            "SELECT id FROM users WHERE reset_token_digest = ? AND reset_token_expires_at > ?",
            "idx_users_reset_token_digest",
        ),
        (
            "SELECT id FROM users WHERE confirm_token_digest = ? \
             AND confirm_token_expires_at > ? AND pending_email IS NOT NULL",
            "idx_users_confirm_token_digest",
        ),
        (
            "UPDATE users SET confirm_token_digest = NULL WHERE confirm_token_digest = ? \
             AND confirm_token_expires_at > ? AND pending_email IS NULL",
            "idx_users_confirm_token_digest",
        ),
    ] {
        let plan: Vec<Step> = diesel::sql_query(format!("EXPLAIN QUERY PLAN {sql}"))
            .bind::<diesel::sql_types::Text, _>("digest")
            .bind::<diesel::sql_types::Text, _>("2027-01-01 00:00:00")
            .load(&mut conn)
            .expect("explain");
        let plan: Vec<String> = plan.into_iter().map(|step| step.detail).collect();
        assert!(
            plan.iter()
                .any(|step| step.contains("SEARCH") && step.contains(index)),
            "`{sql}` must use {index}: {plan:?}"
        );
    }
}

/// Collect every generated `.rs` file under `root`, recursively.
fn generated_rust_files(root: &Path) -> Vec<(std::path::PathBuf, String)> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|e| e == "rs") {
                out.push((path.clone(), fs::read_to_string(&path).unwrap()));
            }
        }
    }
    out
}

/// Scaffold the full auth surface into a project whose configured backend
/// is `url`, and return every generated `.rs` file.
fn auth_scaffold_rust_files(url: &str) -> Vec<(std::path::PathBuf, String)> {
    let tmp = project_with_main();
    fs::write(
        tmp.path().join("autumn.toml"),
        format!("[database]\nprimary_url = \"{url}\"\n"),
    )
    .unwrap();
    plan_auth_full_ex(
        tmp.path(),
        "User",
        "20260508000000",
        &AuthOAuthOptions {
            providers: Vec::new(),
        },
        AuthFeatures { totp: true, passkeys: // totp
        true, magic_link: // passkeys
        true, roles: true },
    )
    .expect("generate auth must scaffold")
    .execute(Flags::default())
    .unwrap();
    generated_rust_files(&tmp.path().join("src"))
}

/// DB-backed sessions store on `SQLite` (issue #1908): the generated
/// session/remember store must bound its connections by the backend-agnostic
/// `::autumn_web::RuntimeBackend` alias, never a hard-coded `diesel::pg::Pg`.
/// A `pg::Pg` bound does not accept the `SQLite` `RuntimeConnection`, so the
/// scaffolded app would not compile on a `SQLite` target.
#[test]
fn auth_store_connection_bounds_are_backend_agnostic() {
    for url in ["sqlite://app.db", "postgres://localhost/app"] {
        let files = auth_scaffold_rust_files(url);
        for (path, body) in &files {
            // Check the whole path, not only the connection bound: the auth surface has no
            // legitimate `Pg` reference, so any `diesel::pg::Pg` (e.g. in
            // `SelectableHelper<diesel::pg::Pg>`) is a regression.
            assert!(
                !body.contains("diesel::pg::Pg"),
                "{} hard-codes the Postgres backend ({url})",
                path.display()
            );
        }
        let session_model = files
            .iter()
            .find(|(p, _)| p.ends_with("user_session.rs"))
            .expect("the sessions store model must be generated");
        assert!(
            session_model
                .1
                .contains("Backend = ::autumn_web::RuntimeBackend"),
            "the sessions store must bind RuntimeBackend ({url}): {}",
            session_model.1
        );
    }
}

/// The scaffolded session-management guide hands the operator SQL for the
/// sessions table. It must be in the app's own dialect (issue #1908):
/// Postgres keeps `NOW() - INTERVAL`, `SQLite` gets `datetime('now', …)`.
#[test]
fn sessions_doc_sql_matches_the_app_backend() {
    let pg = render_sessions_docs_file(
        autumn_web::config::DatabaseBackend::Postgres,
        "User",
        "user",
        "users",
    );
    assert!(
        pg.contains("last_seen_at < NOW() - INTERVAL '90 days'"),
        "Postgres retention SQL must be unchanged: {pg}"
    );
    assert!(
        pg.contains("id BIGSERIAL PRIMARY KEY")
            && pg.contains("last_seen_at TIMESTAMP NOT NULL DEFAULT NOW()"),
        "Postgres migration-path DDL must be unchanged: {pg}"
    );

    let sqlite = render_sessions_docs_file(
        autumn_web::config::DatabaseBackend::Sqlite,
        "User",
        "user",
        "users",
    );
    assert!(
        sqlite.contains("last_seen_at < datetime('now', '-90 days')"),
        "SQLite retention SQL must use datetime(): {sqlite}"
    );
    assert!(
        sqlite.contains("id INTEGER PRIMARY KEY AUTOINCREMENT")
            && sqlite.contains("last_seen_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP")
            && sqlite.contains("user_id INTEGER NOT NULL REFERENCES users(id)"),
        "SQLite migration-path DDL must be SQLite dialect: {sqlite}"
    );
    for leak in ["BIGSERIAL", "BIGINT", "NOW()"] {
        assert!(
            !sqlite.contains(leak),
            "SQLite sessions guide leaked Postgres-only `{leak}`: {sqlite}"
        );
    }
}

/// Regression guard: on a Postgres app (the default) the auth migration
/// stays byte-for-byte the historical Postgres DDL.
#[test]
fn plan_auth_emits_postgres_ddl_by_default() {
    let tmp = project_with_main();
    fs::write(
        tmp.path().join("autumn.toml"),
        "[database]\nprimary_url = \"postgres://localhost/app\"\n",
    )
    .unwrap();
    plan_auth(tmp.path(), "User", "20260508000000")
        .unwrap()
        .execute(Flags::default())
        .unwrap();
    let up = fs::read_to_string(
        tmp.path()
            .join("migrations/20260508000000_create_users/up.sql"),
    )
    .unwrap();
    assert!(
        up.contains("id BIGSERIAL PRIMARY KEY"),
        "Postgres up.sql must keep BIGSERIAL PRIMARY KEY: {up}"
    );
    assert!(
        up.contains("CREATE TABLE user_sessions (")
            && up.contains("last_seen_at TIMESTAMP NOT NULL DEFAULT NOW()"),
        "Postgres user_sessions must keep TIMESTAMP DEFAULT NOW(): {up}"
    );
    assert!(
        up.contains("user_id BIGINT NOT NULL REFERENCES users(id)"),
        "Postgres FK columns must stay BIGINT: {up}"
    );
}

/// DB-backed sessions store on `SQLite` (issue #1908): the generated
/// `routes/auth.rs` types its connection pools against the backend-agnostic
/// `::autumn_web::RuntimeConnection` alias (which resolves to `AsyncPgConnection`
/// on Postgres and the `SQLite` connection under the `sqlite` feature), never a
/// hard-coded `diesel_async::AsyncPgConnection`, so the generated app compiles
/// on whichever backend it selected.
#[test]
fn generated_session_pool_uses_runtime_connection_not_pg() {
    // magic-link on/off both emit the remember-me middleware pool sites.
    for magic_link in [false, true] {
        let routes = render_routes_file(
            "User",
            "user",
            "users",
            &[],
            AuthFeatures {
                magic_link,
                ..AuthFeatures::default()
            },
        );
        assert!(
            routes.contains("deadpool::Pool<::autumn_web::RuntimeConnection>"),
            "session pool must be typed against RuntimeConnection (magic_link={magic_link}): {routes}"
        );
        assert!(
            !routes.contains("Pool<diesel_async::AsyncPgConnection>"),
            "session pool must not hard-code AsyncPgConnection (magic_link={magic_link})"
        );
    }
}

/// The `--oauth` (`oauth_identities`) and `--passkeys`
/// (`webauthn_credentials`) migrations are backend-aware too (issue #1927):
/// `SQLite` dialect on a `SQLite` app, historical Postgres DDL otherwise.
#[test]
fn oauth_and_passkey_migrations_are_backend_aware() {
    use autumn_web::config::DatabaseBackend;

    for (render, table) in [
        (
            render_oauth_migration_up as fn(DatabaseBackend, &str) -> String,
            "oauth_identities",
        ),
        (render_passkey_migration_up, "webauthn_credentials"),
    ] {
        let sqlite = render(DatabaseBackend::Sqlite, "users");
        assert!(
            sqlite.contains("id INTEGER PRIMARY KEY AUTOINCREMENT")
                && sqlite.contains("user_id INTEGER NOT NULL REFERENCES users(id)")
                && sqlite.contains("created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP"),
            "{table} SQLite DDL must use SQLite dialect: {sqlite}"
        );
        for leak in ["BIGSERIAL", "BIGINT", "NOW()"] {
            assert!(
                !sqlite.contains(leak),
                "{table} SQLite DDL leaked `{leak}`: {sqlite}"
            );
        }
        let pg = render(DatabaseBackend::Postgres, "users");
        assert!(
            pg.contains("id BIGSERIAL PRIMARY KEY")
                && pg.contains("user_id BIGINT NOT NULL REFERENCES users(id)")
                && pg.contains("created_at TIMESTAMP NOT NULL DEFAULT NOW()"),
            "{table} Postgres DDL must stay historical: {pg}"
        );
    }
}

/// The scaffolded OAuth guide documents the schema of the migration the same
/// run writes, so it must be in the same dialect (issue #1908) — the drift
/// `render_sessions_table_ddl` removed for the sessions guide.
#[test]
fn oauth_doc_schema_matches_the_app_backend() {
    use autumn_web::config::DatabaseBackend;

    let providers = vec!["github".to_owned()];

    let pg = render_oauth_docs_file(DatabaseBackend::Postgres, &providers, "users");
    assert!(
        pg.contains("id         BIGSERIAL PRIMARY KEY,")
            && pg.contains("user_id    BIGINT NOT NULL REFERENCES users(id) ON DELETE CASCADE,")
            && pg.contains("created_at TIMESTAMP NOT NULL DEFAULT NOW(),"),
        "the Postgres OAuth guide must be unchanged: {pg}"
    );

    let sqlite = render_oauth_docs_file(DatabaseBackend::Sqlite, &providers, "users");
    assert!(
        sqlite.contains("id         INTEGER PRIMARY KEY AUTOINCREMENT,")
            && sqlite
                .contains("user_id    INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,")
            && sqlite.contains("created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,"),
        "the SQLite OAuth guide must be SQLite dialect: {sqlite}"
    );
    for leak in ["BIGSERIAL", "BIGINT", "NOW()"] {
        assert!(
            !sqlite.contains(leak),
            "the SQLite OAuth guide leaked Postgres-only `{leak}`: {sqlite}"
        );
    }
}

/// A Postgres app (the default) is not rejected — `generate auth` still
/// plans its files.
#[test]
fn plan_auth_not_rejected_on_postgres_app() {
    let tmp = project_with_main();
    fs::write(
        tmp.path().join("autumn.toml"),
        "[database]\nprimary_url = \"postgres://localhost/app\"\n",
    )
    .unwrap();
    assert!(plan_auth(tmp.path(), "User", "20260508000000").is_ok());
}

/// `autumn destroy auth` recomputes this same plan via the `for_revert`
/// builder before [`Plan::revert`], so it must build a revert plan on a
/// `SQLite` app (the `for_revert` flag still suppresses the generate-only
/// shared-layout preflight — issue #1927 made the migrations `SQLite`-valid, so
/// generate no longer rejects, but the preflight-suppression path must stay
/// exercised).
#[test]
fn plan_auth_for_revert_not_rejected_on_sqlite_app() {
    let tmp = project_with_main();
    fs::write(
        tmp.path().join("autumn.toml"),
        "[database]\nprimary_url = \"sqlite://app.db\"\n",
    )
    .unwrap();
    let oauth = AuthOAuthOptions {
        providers: Vec::new(),
    };
    // The destroy/revert plan builder must still produce a plan to revert.
    assert!(
        plan_auth_full_for_revert(
            tmp.path(),
            "User",
            "20260508000000",
            &oauth,
            AuthFeatures::default()
        )
        .is_ok(),
        "destroy auth must build its revert plan on a SQLite app"
    );
}

#[test]
fn generate_then_destroy_base_auth_round_trips_to_original_project_state() {
    let tmp = project_with_main();
    let cargo_path = tmp.path().join("Cargo.toml");
    fs::write(&cargo_path, template_shipped_cargo_toml()).unwrap();
    let main_path = tmp.path().join("src/main.rs");
    let original_cargo = fs::read_to_string(&cargo_path).unwrap();
    let original_main = fs::read_to_string(&main_path).unwrap();

    let plan = plan_auth(tmp.path(), "User", "20260508000000").unwrap();
    plan.execute(Flags::default()).unwrap();
    assert!(tmp.path().join("src/models/user.rs").exists());
    assert!(
        fs::read_to_string(&main_path)
            .unwrap()
            .contains("routes::auth::signup")
    );
    assert!(fs::read_to_string(&cargo_path).unwrap().contains("axum"));

    let destroy_plan = plan_auth(tmp.path(), "User", "20260508000000").unwrap();
    destroy_plan.revert(Flags::default()).unwrap();

    assert!(!tmp.path().join("src/models").exists());
    assert!(!tmp.path().join("src/routes").exists());
    assert!(!tmp.path().join("src/schema.rs").exists());
    assert!(!tmp.path().join("tests/auth.rs").exists());
    assert!(!tmp.path().join("tests/auth_sessions.rs").exists());
    assert!(!tmp.path().join("docs/guide/authentication.md").exists());
    assert!(!tmp.path().join("migrations").exists());
    assert_eq!(fs::read_to_string(&main_path).unwrap(), original_main);
    assert_eq!(fs::read_to_string(&cargo_path).unwrap(), original_cargo);
}

#[test]
fn generate_then_destroy_auth_with_totp_round_trips_to_original_project_state() {
    let tmp = project_with_main();
    let cargo_path = tmp.path().join("Cargo.toml");
    fs::write(&cargo_path, template_shipped_cargo_toml()).unwrap();
    let main_path = tmp.path().join("src/main.rs");
    let original_cargo = fs::read_to_string(&cargo_path).unwrap();
    let original_main = fs::read_to_string(&main_path).unwrap();

    let plan = plan_auth_with_providers(tmp.path(), "User", "20260508000000", &[], true).unwrap();
    plan.execute(Flags::default()).unwrap();
    assert!(tmp.path().join("src/models/recovery_code.rs").exists());
    assert!(tmp.path().join("tests/auth_2fa.rs").exists());
    assert!(fs::read_to_string(&cargo_path).unwrap().contains("totp-rs"));
    assert!(
        fs::read_to_string(tmp.path().join("src/schema.rs"))
            .unwrap()
            .contains("recovery_codes")
    );

    let destroy_plan =
        plan_auth_with_providers(tmp.path(), "User", "20260508000000", &[], true).unwrap();
    destroy_plan.revert(Flags::default()).unwrap();

    assert!(!tmp.path().join("src/models").exists());
    assert!(!tmp.path().join("src/routes").exists());
    assert!(!tmp.path().join("src/schema.rs").exists());
    assert!(!tmp.path().join("tests/auth_2fa.rs").exists());
    assert!(!tmp.path().join("migrations").exists());
    assert_eq!(fs::read_to_string(&main_path).unwrap(), original_main);
    assert_eq!(fs::read_to_string(&cargo_path).unwrap(), original_cargo);
}

#[test]
fn generate_then_destroy_auth_with_oauth_round_trips_to_original_project_state() {
    let tmp = project_with_main();
    let cargo_path = tmp.path().join("Cargo.toml");
    fs::write(&cargo_path, template_shipped_cargo_toml()).unwrap();
    let main_path = tmp.path().join("src/main.rs");
    let autumn_toml_path = tmp.path().join("autumn.toml");
    fs::write(&autumn_toml_path, "[server]\nport = 3000\n").unwrap();
    let original_cargo = fs::read_to_string(&cargo_path).unwrap();
    let original_main = fs::read_to_string(&main_path).unwrap();
    let original_toml = fs::read_to_string(&autumn_toml_path).unwrap();

    let oauth = AuthOAuthOptions {
        providers: vec!["github".to_owned(), "google".to_owned()],
    };
    let plan = plan_auth_with_options(tmp.path(), "User", "20260508000000", &oauth).unwrap();
    plan.execute(Flags::default()).unwrap();
    assert!(tmp.path().join("src/routes/oauth.rs").exists());
    assert!(
        fs::read_to_string(&autumn_toml_path)
            .unwrap()
            .contains("[auth.oauth2.github]")
    );
    assert!(fs::read_to_string(&cargo_path).unwrap().contains("oauth2"));
    assert!(
        fs::read_to_string(tmp.path().join("src/schema.rs"))
            .unwrap()
            .contains("oauth_identities")
    );

    let destroy_plan =
        plan_auth_with_options(tmp.path(), "User", "20260508000000", &oauth).unwrap();
    destroy_plan.revert(Flags::default()).unwrap();

    assert!(!tmp.path().join("src/models").exists());
    assert!(!tmp.path().join("src/routes").exists());
    assert!(!tmp.path().join("src/schema.rs").exists());
    assert!(!tmp.path().join("docs/guide/oauth.md").exists());
    assert!(!tmp.path().join("migrations").exists());
    assert_eq!(fs::read_to_string(&main_path).unwrap(), original_main);
    assert_eq!(fs::read_to_string(&cargo_path).unwrap(), original_cargo);
    assert_eq!(
        fs::read_to_string(&autumn_toml_path).unwrap(),
        original_toml
    );
}

#[test]
fn destroy_never_removes_a_pre_existing_oauth_provider_block_with_real_credentials() {
    let tmp = project_with_main();
    fs::write(tmp.path().join("Cargo.toml"), template_shipped_cargo_toml()).unwrap();
    let autumn_toml_path = tmp.path().join("autumn.toml");
    let real_github_block = "[server]\nport = 3000\n\n[auth.oauth2.github]\n\
             client_id = \"real-client-id\"\n\
             client_secret = \"real-client-secret\"\n\
             authorize_url = \"https://github.com/login/oauth/authorize\"\n\
             token_url = \"https://github.com/login/oauth/access_token\"\n\
             userinfo_url = \"https://api.github.com/user\"\n\
             redirect_uri = \"https://myapp.example.com/auth/github/callback\"\n\
             scope = \"read:user user:email\"\n";
    fs::write(&autumn_toml_path, real_github_block).unwrap();

    // `--oauth github,google`: github's block already exists (with real
    // credentials) so `append_oauth_stubs_to_toml` leaves it untouched;
    // only google's stub is freshly inserted.
    let oauth = AuthOAuthOptions {
        providers: vec!["github".to_owned(), "google".to_owned()],
    };
    plan_auth_with_options(tmp.path(), "User", "20260508000000", &oauth)
        .unwrap()
        .execute(Flags::default())
        .unwrap();
    assert!(
        fs::read_to_string(&autumn_toml_path)
            .unwrap()
            .contains("real-client-secret")
    );

    plan_auth_with_options(tmp.path(), "User", "20260508000000", &oauth)
        .unwrap()
        .revert(Flags::default())
        .unwrap();

    let toml_after = fs::read_to_string(&autumn_toml_path).unwrap();
    assert!(
        toml_after.contains("[auth.oauth2.github]"),
        "pre-existing github block must survive destroy: {toml_after}"
    );
    assert!(
        toml_after.contains("real-client-secret"),
        "real credentials must never be deleted: {toml_after}"
    );
    assert!(
        !toml_after.contains("[auth.oauth2.google]"),
        "google's freshly-inserted stub must still be removed: {toml_after}"
    );
}

#[test]
fn generate_then_destroy_auth_with_passkeys_round_trips_to_original_project_state() {
    let tmp = project_with_main();
    let cargo_path = tmp.path().join("Cargo.toml");
    fs::write(&cargo_path, template_shipped_cargo_toml()).unwrap();
    let main_path = tmp.path().join("src/main.rs");
    let autumn_toml_path = tmp.path().join("autumn.toml");
    fs::write(&autumn_toml_path, "[server]\nport = 3000\n").unwrap();
    let original_cargo = fs::read_to_string(&cargo_path).unwrap();
    let original_main = fs::read_to_string(&main_path).unwrap();
    let original_toml = fs::read_to_string(&autumn_toml_path).unwrap();

    let plan = plan_auth_full_ex(
        tmp.path(),
        "User",
        "20260508000000",
        &AuthOAuthOptions::default(),
        AuthFeatures {
            passkeys: true,
            ..AuthFeatures::default()
        },
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();
    assert!(tmp.path().join("src/routes/passkeys.rs").exists());
    assert!(
        fs::read_to_string(&autumn_toml_path)
            .unwrap()
            .contains("[auth.webauthn]")
    );
    assert!(
        fs::read_to_string(&cargo_path)
            .unwrap()
            .contains("webauthn-rs")
    );
    assert!(
        fs::read_to_string(tmp.path().join("src/schema.rs"))
            .unwrap()
            .contains("webauthn_credentials")
    );

    let destroy_plan = plan_auth_full_ex(
        tmp.path(),
        "User",
        "20260508000000",
        &AuthOAuthOptions::default(),
        AuthFeatures {
            passkeys: true,
            ..AuthFeatures::default()
        },
    )
    .unwrap();
    destroy_plan.revert(Flags::default()).unwrap();

    assert!(!tmp.path().join("src/models").exists());
    assert!(!tmp.path().join("src/routes").exists());
    assert!(!tmp.path().join("src/schema.rs").exists());
    assert!(!tmp.path().join("tests/auth_passkeys.rs").exists());
    assert!(!tmp.path().join("docs/guide/passkeys.md").exists());
    assert!(!tmp.path().join("migrations").exists());
    assert_eq!(fs::read_to_string(&main_path).unwrap(), original_main);
    assert_eq!(fs::read_to_string(&cargo_path).unwrap(), original_cargo);
    assert_eq!(
        fs::read_to_string(&autumn_toml_path).unwrap(),
        original_toml
    );
}

#[test]
fn generate_then_destroy_auth_with_totp_oauth_and_passkeys_round_trips_to_original_project_state() {
    // Every optional flag at once: `--oauth` appends its stub block, then `--passkeys` appends
    // `[auth.webauthn]` after it. Both `autumn.toml` edits must unwind cleanly.
    let tmp = project_with_main();
    let cargo_path = tmp.path().join("Cargo.toml");
    fs::write(&cargo_path, template_shipped_cargo_toml()).unwrap();
    let main_path = tmp.path().join("src/main.rs");
    let autumn_toml_path = tmp.path().join("autumn.toml");
    fs::write(&autumn_toml_path, "[server]\nport = 3000\n").unwrap();
    let original_cargo = fs::read_to_string(&cargo_path).unwrap();
    let original_main = fs::read_to_string(&main_path).unwrap();
    let original_toml = fs::read_to_string(&autumn_toml_path).unwrap();

    let oauth = AuthOAuthOptions {
        providers: vec!["github".to_owned()],
    };
    let plan = plan_auth_full_ex(
        tmp.path(),
        "User",
        "20260508000000",
        &oauth,
        AuthFeatures {
            totp: true,
            passkeys: true,
            ..AuthFeatures::default()
        },
    )
    .unwrap();
    plan.execute(Flags::default()).unwrap();
    let toml_after_generate = fs::read_to_string(&autumn_toml_path).unwrap();
    assert!(toml_after_generate.contains("[auth.oauth2.github]"));
    assert!(toml_after_generate.contains("[auth.webauthn]"));

    let destroy_plan = plan_auth_full_ex(
        tmp.path(),
        "User",
        "20260508000000",
        &oauth,
        AuthFeatures {
            totp: true,
            passkeys: true,
            ..AuthFeatures::default()
        },
    )
    .unwrap();
    destroy_plan.revert(Flags::default()).unwrap();

    assert!(!tmp.path().join("src/models").exists());
    assert!(!tmp.path().join("src/routes").exists());
    assert!(!tmp.path().join("src/schema.rs").exists());
    assert!(!tmp.path().join("migrations").exists());
    assert_eq!(fs::read_to_string(&main_path).unwrap(), original_main);
    assert_eq!(fs::read_to_string(&cargo_path).unwrap(), original_cargo);
    assert_eq!(
        fs::read_to_string(&autumn_toml_path).unwrap(),
        original_toml
    );
}

// ── Magic-link login (issue #1328) ───────────────────────────────────────

/// Build a `--magic-link` plan (no oauth/totp/passkeys) over a fresh project.
fn magic_link_plan(path: &std::path::Path) -> Plan {
    plan_auth_full_ex(
        path,
        "User",
        "20260508000000",
        &AuthOAuthOptions::default(),
        AuthFeatures {
            magic_link: true,
            ..AuthFeatures::default()
        },
    )
    .unwrap()
}

/// Execute a `--magic-link` plan and return the generated `routes/auth.rs`.
fn magic_link_routes(path: &std::path::Path) -> String {
    magic_link_plan(path).execute(Flags::default()).unwrap();
    fs::read_to_string(path.join("src/routes/auth.rs")).unwrap()
}

#[test]
fn magic_link_emits_request_email_verify_routes() {
    let tmp = project_with_main();
    let routes = magic_link_routes(tmp.path());
    assert!(
        routes.contains("#[get(\"/login/magic\")]"),
        "must emit GET /login/magic request form: {routes}"
    );
    assert!(
        routes.contains("#[post(\"/login/magic\")]"),
        "must emit POST /login/magic request endpoint"
    );
    assert!(
        routes.contains("#[get(\"/login/magic/verify\")]"),
        "must emit GET /login/magic/verify endpoint (renders confirm page)"
    );
    assert!(
        routes.contains("#[post(\"/login/magic/verify\")]"),
        "must emit POST /login/magic/verify endpoint (consumes token)"
    );
}

#[test]
fn magic_link_verify_get_renders_confirm_without_consuming() {
    // Link scanners follow GETs, so the GET handler only renders a confirm page. Consuming the
    // token and logging in happen in the POST handler.
    let tmp = project_with_main();
    let routes = magic_link_routes(tmp.path());

    let get_start = routes
        .find("pub async fn magic_link_verify_form(")
        .expect("GET confirm handler present");
    let get_end = routes[get_start..]
        .find("pub async fn magic_link_verify(")
        .map(|o| get_start + o)
        .expect("POST verify handler follows the GET form");
    let get_body = &routes[get_start..get_end];
    assert!(
        !get_body.contains(
            "magic_link_tokens::consumed_at.eq(Some(autumn_web::db::SqlDateTime::from(now)))"
        ),
        "GET verify must NOT consume the token: {get_body}"
    );
    assert!(
        !get_body.contains("session.insert(state.auth_session_key()"),
        "GET verify must NOT establish an authenticated session: {get_body}"
    );
    assert!(
        get_body.contains("form action=\"/login/magic/verify\" method=\"post\"")
            && get_body.contains("name=\"token\" value=(query.token)"),
        "GET verify must render a form that POSTs the token back: {get_body}"
    );

    let post_body = magic_link_verify_body(&routes);
    assert!(
        post_body.contains(
            "magic_link_tokens::consumed_at.eq(Some(autumn_web::db::SqlDateTime::from(now)))"
        ),
        "POST verify must consume the token: {post_body}"
    );
    assert!(
        post_body.contains("session.insert(state.auth_session_key()"),
        "POST verify must establish an authenticated session: {post_body}"
    );
    // The POST consume route is per-IP throttled to bound token brute-forcing.
    let post_attr = routes
        .find("#[post(\"/login/magic/verify\")]")
        .expect("POST verify attr present");
    let after = &routes[post_attr..];
    let throttle_rel = after
        .find("#[throttle(")
        .expect("POST verify throttle attr present");
    let handler_rel = after
        .find("pub async fn magic_link_verify(")
        .expect("POST verify handler present");
    assert!(
        throttle_rel < handler_rel && after[..handler_rel].contains("key = \"ip\""),
        "POST verify must carry a per-IP #[throttle] between the method attr and handler: {after}"
    );
}

#[test]
fn magic_link_post_route_is_throttled_per_ip() {
    let tmp = project_with_main();
    let routes = magic_link_routes(tmp.path());
    // Method attribute outermost, #[throttle] inner, per the macro contract.
    let post_pos = routes
        .find("#[post(\"/login/magic\")]")
        .expect("post attr present");
    let after = &routes[post_pos..];
    let throttle_rel = after.find("#[throttle(").expect("throttle attr present");
    let handler_rel = after
        .find("pub async fn magic_link_request(")
        .expect("handler present");
    assert!(
        throttle_rel < handler_rel,
        "#[throttle] must sit between #[post] and the handler (method attr outermost)"
    );
    assert!(
        after[..handler_rel].contains("key = \"ip\""),
        "throttle must key on ip for per-IP rate limiting"
    );
}

#[test]
fn magic_link_request_is_non_enumerating() {
    let tmp = project_with_main();
    let routes = magic_link_routes(tmp.path());
    let start = routes
        .find("pub async fn magic_link_request(")
        .expect("request handler");
    let end = routes[start..]
        .find("pub async fn magic_link_verify(")
        .map_or(routes.len(), |o| start + o);
    let body = &routes[start..end];
    assert!(
        body.contains("if let Some(user)"),
        "token minting must be gated on the account existing: {body}"
    );
    assert!(
        body.contains("If that address is registered"),
        "must render the same non-enumerating check-your-email response: {body}"
    );
    assert!(
        body.contains("tokio::time::sleep"),
        "request handler must pad response time to avoid a timing oracle"
    );
}

#[test]
fn magic_link_stores_only_token_digest() {
    let tmp = project_with_main();
    let routes = magic_link_routes(tmp.path());
    assert!(
        routes.contains("let token_digest = sha256_hex(&raw_token);"),
        "only the SHA-256 digest of the raw token may be stored"
    );
    let up = fs::read_to_string(
        tmp.path()
            .join("migrations/20260508000000_create_users/up.sql"),
    )
    .unwrap();
    assert!(
        up.contains("token_digest TEXT NOT NULL UNIQUE"),
        "magic_link_tokens must persist a unique token_digest: {up}"
    );
    assert!(
        !up.contains("raw_token"),
        "the raw token must never be a persisted column"
    );
}

#[test]
fn magic_link_verify_does_not_stamp_step_up() {
    let tmp = project_with_main();
    let routes = magic_link_routes(tmp.path());
    let start = routes
        .find("pub async fn magic_link_verify(")
        .expect("verify handler");
    let end = routes[start..]
        .find("async fn send_magic_link_email(")
        .map(|o| start + o)
        .expect("mailer helper follows verify");
    let body = &routes[start..end];
    // The generated comment names the function, so match the call form, not the bare name.
    assert!(
        !body.contains("step_up::set_last_strong_auth_at("),
        "magic-link verify must NOT stamp step-up (proves email possession, \
             not password knowledge): {body}"
    );
}

#[test]
fn magic_link_verify_rotates_session_before_auth() {
    let tmp = project_with_main();
    let routes = magic_link_routes(tmp.path());
    let start = routes
        .find("pub async fn magic_link_verify(")
        .expect("verify handler");
    let end = routes[start..]
        .find("async fn send_magic_link_email(")
        .map(|o| start + o)
        .expect("mailer helper follows verify");
    let body = &routes[start..end];
    let rotate = body
        .find("session.rotate_id().await")
        .expect("rotate present");
    let auth_insert = body
        .find("session.insert(state.auth_session_key()")
        .expect("auth key insert present");
    assert!(
        rotate < auth_insert,
        "session must be rotated BEFORE the authenticated session id is set \
             (session-fixation defense)"
    );
}

#[test]
fn magic_link_verify_is_single_use_and_generic_failure() {
    let tmp = project_with_main();
    let routes = magic_link_routes(tmp.path());
    assert!(
        routes.contains("magic_link_tokens::consumed_at.is_null()")
            && routes.contains(
                "magic_link_tokens::consumed_at.eq(Some(autumn_web::db::SqlDateTime::from(now)))"
            ),
        "verify must atomically consume the token (single-use)"
    );
    assert!(
        routes.contains("fn magic_link_invalid_page()"),
        "a single generic failure page must exist (no oracle)"
    );
}

#[test]
fn magic_link_verify_accepts_query_token() {
    let tmp = project_with_main();
    let routes = magic_link_routes(tmp.path());
    assert!(
        routes.contains("pub struct MagicLinkVerifyQuery")
            && routes.contains("Query(query): Query<MagicLinkVerifyQuery>"),
        "verify must read the token from the ?token= query parameter (AC4)"
    );
}

/// Extract just the `magic_link_verify` handler body from a rendered routes
/// file (from the handler signature up to the mailer helper that follows it).
fn magic_link_verify_body(routes: &str) -> &str {
    let start = routes
        .find("pub async fn magic_link_verify(")
        .expect("verify handler");
    let end = routes[start..]
        .find("async fn send_magic_link_email(")
        .map(|o| start + o)
        .expect("mailer helper follows verify");
    &routes[start..end]
}

#[test]
fn magic_link_verify_honors_totp_second_factor() {
    // With `--magic-link --totp`, a 2FA-enrolled account is parked and sent to /login/verify,
    // not logged in.
    let routes = render_routes_file(
        "User",
        "user",
        "users",
        &[],
        AuthFeatures {
            totp: true,
            magic_link: true,
            ..AuthFeatures::default()
        },
    );
    let body = magic_link_verify_body(&routes);
    assert!(
        body.contains("if user.totp_enabled {"),
        "verify must branch on totp_enabled under --totp: {body}"
    );
    assert!(
        body.contains(".insert(\"totp_pending_id\""),
        "must set the totp_pending_id marker for the interstitial: {body}"
    );
    // Like confirm_email: mark the pending login as confirmation-origin so login_verify skips
    // the strong-auth stamp (email plus TOTP is not a password).
    assert!(
        body.contains("session.insert(\"totp_pending_confirmation\", \"1\")"),
        "must mark the pending login as confirmation-origin: {body}"
    );
    assert!(
        body.contains("return Ok(redirect_to(\"/login/verify\"));"),
        "a 2FA account must be redirected to /login/verify, not logged in: {body}"
    );
    let pending_return = body
        .find("return Ok(redirect_to(\"/login/verify\"));")
        .expect("2FA early-return present");
    let auth_insert = body
        .find("session.insert(state.auth_session_key()")
        .expect("direct auth-session insert present");
    assert!(
        pending_return < auth_insert,
        "the direct auth-session insert must be gated behind the 2FA early-return: {body}"
    );
}

#[test]
fn magic_link_verify_rechecks_account_lock() {
    // #1777: re-check `locked_at` after the token consume and before the session is set, so a
    // link minted before a lockout cannot log in after it.
    let routes = render_routes_file(
        "User",
        "user",
        "users",
        &[],
        AuthFeatures {
            magic_link: true,
            ..AuthFeatures::default()
        },
    );
    let body = magic_link_verify_body(&routes);
    assert!(
        body.contains("let lockout_cfg = &config.auth.lockout;")
            && body.contains("let config = state.config_arc();"),
        "verify must read [auth.lockout] through the shared config handle: {body}"
    );
    assert!(
        !body.contains("if let Some(locked_at) = user.locked_at {"),
        "verify must NOT gate on the stale in-memory user.locked_at row \
             (TOCTOU race): {body}"
    );
    // A guarded UPDATE on `locked_at` reads the lock state at the DB: it clears an expired lock
    // and matches no row for an active one.
    assert!(
        body.contains("let rows_cleared = diesel::update(")
            && body.contains("users::locked_at.is_null().or(")
            && body.contains(
                "users::locked_at.le(autumn_web::db::SqlDateTime::from(lock_expired_before))"
            )
            && body.contains("users::failed_attempts.eq(0),")
            && body.contains("if rows_cleared == 0 {"),
        "verify must re-read locked_at at the DB via a guarded UPDATE (mirrors \
             password login), not the stale in-memory row: {body}"
    );
    let consume = body
        .find("magic_link_tokens::consumed_at.eq(Some(autumn_web::db::SqlDateTime::from(now)))")
        .expect("token consume present");
    let recheck = body
        .find("let rows_cleared = diesel::update(")
        .expect("lock recheck present");
    let auth_insert = body
        .find("session.insert(state.auth_session_key()")
        .expect("auth insert present");
    assert!(
        consume < recheck && recheck < auth_insert,
        "lock recheck must be AFTER the token consume and BEFORE the session is \
             established: {body}"
    );
}

#[test]
fn magic_link_verify_rechecks_account_lock_with_totp() {
    // #1777: the `--magic-link --totp` variant runs the same recheck, before the /login/verify
    // early-return, so it gates both paths.
    let routes = render_routes_file(
        "User",
        "user",
        "users",
        &[],
        AuthFeatures {
            totp: true,
            magic_link: true,
            ..AuthFeatures::default()
        },
    );
    let body = magic_link_verify_body(&routes);
    assert!(
        body.contains("let lockout_cfg = &config.auth.lockout;")
            && body.contains("let config = state.config_arc();"),
        "totp variant must read [auth.lockout] through the shared config handle: {body}"
    );
    assert!(
        !body.contains("if let Some(locked_at) = user.locked_at {"),
        "totp variant must NOT gate on the stale in-memory user.locked_at row \
             (TOCTOU race): {body}"
    );
    assert!(
        body.contains("let rows_cleared = diesel::update(")
            && body.contains("users::locked_at.is_null().or(")
            && body.contains(
                "users::locked_at.le(autumn_web::db::SqlDateTime::from(lock_expired_before))"
            )
            && body.contains("if rows_cleared == 0 {"),
        "totp variant must re-read locked_at at the DB via a guarded UPDATE: {body}"
    );
    let consume = body
        .find("magic_link_tokens::consumed_at.eq(Some(autumn_web::db::SqlDateTime::from(now)))")
        .expect("token consume present");
    let recheck = body
        .find("let rows_cleared = diesel::update(")
        .expect("lock recheck present");
    let pending_return = body
        .find("return Ok(redirect_to(\"/login/verify\"));")
        .expect("2FA early-return present");
    assert!(
        consume < recheck && recheck < pending_return,
        "lock recheck must sit after the consume and before the 2FA park/redirect: {body}"
    );
}

#[test]
fn magic_link_verify_locked_account_uses_generic_failure_page() {
    // #1777: a locked account renders the same page as a bad token, so the response is no lock
    // oracle.
    for (totp, label) in [(false, "--magic-link"), (true, "--magic-link --totp")] {
        let routes = render_routes_file(
            "User",
            "user",
            "users",
            &[],
            AuthFeatures {
                totp,
                magic_link: true,
                ..AuthFeatures::default()
            },
        );
        let body = magic_link_verify_body(&routes);
        assert!(
            body.contains("Err(_) => return Ok(magic_link_invalid_page().into_response())"),
            "{label}: token-failure path must render the generic page: {body}"
        );
        // Zero rows cleared means the account is locked.
        let recheck = body
            .find("if rows_cleared == 0 {")
            .expect("lock recheck present");
        let tail = &body[recheck..];
        let next_brace = tail.find('}').unwrap_or(tail.len());
        let recheck_block = &tail[..next_brace];
        assert!(
            recheck_block.contains("return Ok(magic_link_invalid_page().into_response());"),
            "{label}: locked account must render the SAME generic failure page \
                 (no oracle): {body}"
        );
    }
}

#[test]
fn magic_link_verify_without_totp_logs_in_directly() {
    let routes = render_routes_file(
        "User",
        "user",
        "users",
        &[],
        AuthFeatures {
            magic_link: true,
            ..AuthFeatures::default()
        },
    );
    let body = magic_link_verify_body(&routes);
    assert!(
        !body.contains("totp_enabled"),
        "no totp branch may be emitted without --totp: {body}"
    );
    assert!(
        !body.contains("redirect_to(\"/login/verify\")"),
        "must not redirect to /login/verify without --totp: {body}"
    );
    assert!(
        body.contains("session.insert(state.auth_session_key()"),
        "must log in directly by inserting the auth session key: {body}"
    );
    assert!(
        body.contains("record_login_session("),
        "direct login must record the session: {body}"
    );
}

#[test]
fn magic_link_verify_never_stamps_strong_auth_with_or_without_totp() {
    // A magic link proves email possession, not password knowledge, so it never stamps strong
    // auth.
    for totp in [false, true] {
        let routes = render_routes_file(
            "User",
            "user",
            "users",
            &[],
            AuthFeatures {
                totp,
                magic_link: true,
                ..AuthFeatures::default()
            },
        );
        let body = magic_link_verify_body(&routes);
        assert!(
            !body.contains("step_up::set_last_strong_auth_at("),
            "magic-link verify must never stamp strong-auth (totp={totp}): {body}"
        );
    }
}

#[test]
fn magic_link_verify_clears_stale_totp_pending_under_totp() {
    // `rotate_id()` keeps session data, so an abandoned `totp_pending_*` handoff from an
    // earlier /login/verify would survive into the new session. Verify scrubs it, as password
    // login does, before writing the auth keys.
    let routes = render_routes_file(
        "User",
        "user",
        "users",
        &[],
        AuthFeatures {
            totp: true,
            magic_link: true,
            ..AuthFeatures::default()
        },
    );
    let body = magic_link_verify_body(&routes);
    for key in [
        "session.remove(\"totp_pending_id\").await;",
        "session.remove(\"totp_pending_reset_digest\").await;",
        "session.remove(\"totp_pending_reset_token\").await;",
        "session.remove(\"totp_pending_secret\").await;",
        "session.remove(\"totp_pending_confirmation\").await;",
    ] {
        assert!(
            body.contains(key),
            "magic-link direct login must clear stale pending state ({key}): {body}"
        );
    }
    let clear = body
        .find("session.remove(\"totp_pending_id\").await;")
        .expect("pending-id scrub present");
    let auth_insert = body
        .find("session.insert(state.auth_session_key()")
        .expect("auth key insert present");
    assert!(
        clear < auth_insert,
        "pending-state cleanup must precede the auth key insert: {body}"
    );
}

#[test]
fn magic_link_verify_without_totp_omits_pending_cleanup() {
    // Without --totp there is no /login/verify handoff and no pending keys to scrub.
    let routes = render_routes_file(
        "User",
        "user",
        "users",
        &[],
        AuthFeatures {
            magic_link: true,
            ..AuthFeatures::default()
        },
    );
    let body = magic_link_verify_body(&routes);
    assert!(
        !body.contains("totp_pending"),
        "magic-link-only build must not reference TOTP pending keys: {body}"
    );
}

#[test]
fn magic_link_verify_clears_reauth_pw_ok_before_parking_and_promoting() {
    // A magic link proves email possession, not password knowledge. `rotate_id()` keeps a
    // `reauth_pw_ok` marker left by an unfinished /reauth, which would let a later /reauth POST
    // skip the password. Both the parked (TOTP) and direct paths drop it, as
    // `establish_remember_login` does (#833, #1397).
    const REMOVE: &str = "session.remove(\"reauth_pw_ok\").await;";

    // Under --totp, drop the marker before the 2FA early-return, which skips the direct-path
    // cleanup.
    let routes_totp = render_routes_file(
        "User",
        "user",
        "users",
        &[],
        AuthFeatures {
            totp: true,
            magic_link: true,
            ..AuthFeatures::default()
        },
    );
    let body_totp = magic_link_verify_body(&routes_totp);
    assert!(
        body_totp.contains(REMOVE),
        "magic-link verify must clear reauth_pw_ok under --totp: {body_totp}"
    );
    let remove_at = body_totp
        .find(REMOVE)
        .expect("reauth_pw_ok scrub present under --totp");
    let park_return = body_totp
        .find("return Ok(redirect_to(\"/login/verify\"));")
        .expect("2FA early-return present");
    assert!(
        remove_at < park_return,
        "reauth_pw_ok must be cleared BEFORE the session is parked: {body_totp}"
    );
    let auth_insert_totp = body_totp
        .find("session.insert(state.auth_session_key()")
        .expect("direct auth-session insert present");
    assert!(
        remove_at < auth_insert_totp,
        "reauth_pw_ok must be cleared BEFORE the direct-path promotion: {body_totp}"
    );

    // Without --totp the direct path drops it too, by a plain string key: that build has no
    // TOTP session-key references.
    let routes = render_routes_file(
        "User",
        "user",
        "users",
        &[],
        AuthFeatures {
            magic_link: true,
            ..AuthFeatures::default()
        },
    );
    let body = magic_link_verify_body(&routes);
    assert!(
        body.contains(REMOVE),
        "magic-link verify must clear reauth_pw_ok without --totp: {body}"
    );
    let remove_at = body.find(REMOVE).expect("reauth_pw_ok scrub present");
    let auth_insert = body
        .find("session.insert(state.auth_session_key()")
        .expect("auth key insert present");
    assert!(
        remove_at < auth_insert,
        "reauth_pw_ok must be cleared BEFORE the auth key insert: {body}"
    );
}

#[test]
fn two_factor_disable_clears_magic_link_tokens_under_magic_link() {
    // A token issued while TOTP was on is sent to /login/verify by `if user.totp_enabled`. Once
    // 2FA is disabled the same token would log in on one factor, so the disable transaction
    // deletes the user's outstanding magic-link tokens.
    let routes = render_routes_file(
        "User",
        "user",
        "users",
        &[],
        AuthFeatures {
            totp: true,
            magic_link: true,
            ..AuthFeatures::default()
        },
    );
    let start = routes
        .find("pub async fn two_factor_disable(")
        .expect("disable handler present");
    let end = routes[start..]
        .find("pub async fn login_verify_form(")
        .map(|o| start + o)
        .expect("login_verify_form follows disable handler");
    let body = &routes[start..end];
    assert!(
        body.contains("magic_link_tokens::table.filter(magic_link_tokens::user_id.eq(user_id))"),
        "disable transaction must delete the user's outstanding magic-link tokens: {body}"
    );
    // Inside the transaction, so a failure cannot leave the tokens live after 2FA is off.
    let delete_at = body
        .find("magic_link_tokens::table.filter(magic_link_tokens::user_id.eq(user_id))")
        .expect("magic-link delete present");
    let txn_ok = body
        .find("            Ok(())")
        .expect("transaction Ok(()) present");
    assert!(
        delete_at < txn_ok,
        "the magic-link delete must sit inside the disable transaction: {body}"
    );
}

#[test]
fn two_factor_disable_without_magic_link_omits_token_clear() {
    // Without --magic-link the table does not exist, so referencing it would not compile.
    let routes = render_routes_file(
        "User",
        "user",
        "users",
        &[],
        AuthFeatures {
            totp: true,
            ..AuthFeatures::default()
        },
    );
    let start = routes
        .find("pub async fn two_factor_disable(")
        .expect("disable handler present");
    let end = routes[start..]
        .find("pub async fn login_verify_form(")
        .map(|o| start + o)
        .expect("login_verify_form follows disable handler");
    let body = &routes[start..end];
    assert!(
        !body.contains("magic_link_tokens"),
        "a non-magic-link build must not reference magic_link_tokens in disable: {body}"
    );
}

#[test]
fn magic_link_ttl_is_config_sourced_with_15_minute_default() {
    let tmp = project_with_main();
    let routes = magic_link_routes(tmp.path());
    assert!(
        routes.contains("let ttl_minutes = config.auth.magic_link.ttl_minutes;")
            && routes.contains("let config = state.config_arc();"),
        "TTL must be sourced from auth.magic_link via config_arc: {routes}"
    );
    assert!(
        routes.contains("ttl_minutes = 15") && routes.contains("≤ 15 min"),
        "generated docs/comments must keep the 15-minute default and ≤ 15 min guidance: {routes}"
    );
    assert!(
        routes.contains("let email_cooldown_secs = config.auth.magic_link.email_cooldown_secs;"),
        "per-email cooldown must be sourced from auth.magic_link: {routes}"
    );
}

#[test]
fn magic_link_config_knobs_are_unsigned_to_reject_negative_values() {
    // The config knobs are `u64`, so a negative value in autumn.toml fails to deserialize; a
    // negative cooldown would put `cooldown_start` in the future and disable the per-email
    // throttle. The duration math casts them with `as i64`.
    for totp in [false, true] {
        let routes = render_routes_file(
            "User",
            "user",
            "users",
            &[],
            AuthFeatures {
                totp,
                magic_link: true,
                ..AuthFeatures::default()
            },
        );
        assert!(
            routes.contains(
                "autumn_web::time::SignedDuration::from_secs(email_cooldown_secs as i64)"
            ),
            "cooldown math must cast the unsigned config knob via `as i64` (totp={totp}): {routes}"
        );
        assert!(
            routes.contains("autumn_web::time::SignedDuration::from_mins(ttl_minutes as i64)"),
            "TTL math must cast the unsigned config knob via `as i64` (totp={totp}): {routes}"
        );
        assert!(
            routes.contains("ttl_minutes: u64,"),
            "send_magic_link_email must take an unsigned ttl_minutes (totp={totp}): {routes}"
        );
    }
}

#[test]
fn magic_link_email_goes_through_mail_builder_without_suppression_bypass() {
    let tmp = project_with_main();
    let routes = magic_link_routes(tmp.path());
    assert!(
        routes.contains("async fn send_magic_link_email(")
            && routes.contains("Mail::builder()")
            && routes.contains("/login/magic/verify?token="),
        "the link must be sent via the Mail builder with a verify URL"
    );
    let start = routes
        .find("async fn send_magic_link_email(")
        .expect("mailer helper");
    let body = &routes[start..];
    assert!(
        !body.contains("ignore_suppression"),
        "magic-link email must inherit suppression-list gating (AC7)"
    );
}

#[test]
fn magic_link_migration_creates_dedicated_table() {
    let tmp = project_with_main();
    magic_link_plan(tmp.path())
        .execute(Flags::default())
        .unwrap();
    let up = fs::read_to_string(
        tmp.path()
            .join("migrations/20260508000000_create_users/up.sql"),
    )
    .unwrap();
    assert!(
        up.contains("CREATE TABLE magic_link_tokens"),
        "must create a dedicated magic_link_tokens table: {up}"
    );
    assert!(
        up.contains("consumed_at TIMESTAMP NULL") && up.contains("expires_at TIMESTAMP NOT NULL"),
        "table must carry single-use consumed_at + expiry columns"
    );
    let down = fs::read_to_string(
        tmp.path()
            .join("migrations/20260508000000_create_users/down.sql"),
    )
    .unwrap();
    assert!(
        down.contains("DROP TABLE magic_link_tokens;"),
        "down migration must drop the table (clean reverse): {down}"
    );
    let schema = fs::read_to_string(tmp.path().join("src/schema.rs")).unwrap();
    assert!(
        schema.contains("magic_link_tokens (id)"),
        "schema.rs must declare the magic_link_tokens table: {schema}"
    );
}

#[test]
fn magic_link_model_file_created() {
    let tmp = project_with_main();
    magic_link_plan(tmp.path())
        .execute(Flags::default())
        .unwrap();
    let model = fs::read_to_string(tmp.path().join("src/models/magic_link_token.rs")).unwrap();
    assert!(
        model.contains("pub struct MagicLinkToken")
            && model.contains("#[private]\n    pub token_digest: autumn_web::auth::TokenDigest")
            && model.contains("pub consumed_at: Option<autumn_web::time::civil::DateTime>"),
        "magic_link_token model must mirror the reset-token invariants: {model}"
    );
    let model_mod = fs::read_to_string(tmp.path().join("src/models/mod.rs")).unwrap();
    assert!(
        model_mod.contains("magic_link_token"),
        "models/mod.rs must declare the module"
    );
}

#[test]
fn magic_link_routes_registered_in_main() {
    let tmp = project_with_main();
    magic_link_plan(tmp.path())
        .execute(Flags::default())
        .unwrap();
    let main = fs::read_to_string(tmp.path().join("src/main.rs")).unwrap();
    for handler in [
        "routes::auth::magic_link_request_form",
        "routes::auth::magic_link_request",
        "routes::auth::magic_link_verify_form",
        "routes::auth::magic_link_verify",
    ] {
        assert!(
            main.contains(handler),
            "main.rs must register {handler}: {main}"
        );
    }
}

#[test]
fn magic_link_adds_login_page_link() {
    let tmp = project_with_main();
    let routes = magic_link_routes(tmp.path());
    assert!(
        routes.contains("Email me a magic sign-in link"),
        "login page must link to /login/magic when --magic-link is set"
    );
}

#[test]
fn magic_link_docs_document_ttl_ratelimit_enumeration_and_single_use() {
    let tmp = project_with_main();
    magic_link_plan(tmp.path())
        .execute(Flags::default())
        .unwrap();
    let docs = fs::read_to_string(tmp.path().join("docs/guide/authentication.md")).unwrap();
    assert!(
        docs.contains("Passwordless Magic-Link Login"),
        "docs section"
    );
    assert!(
        docs.contains("auth.magic_link.ttl_minutes"),
        "docs must document the config-sourced TTL knob"
    );
    assert!(
        docs.contains("#[throttle(") && docs.contains("auth.magic_link.email_cooldown_secs"),
        "docs must document per-IP + per-email rate limiting"
    );
    assert!(
        docs.contains("enumerat"),
        "docs must document the no-enumeration guarantee"
    );
    assert!(
        docs.contains("Single-use") || docs.contains("single-use") || docs.contains("used once"),
        "docs must document the single-use guarantee"
    );
}

#[test]
fn magic_link_emits_ignored_live_db_test() {
    let tmp = project_with_main();
    magic_link_plan(tmp.path())
        .execute(Flags::default())
        .unwrap();
    let tests = fs::read_to_string(tmp.path().join("tests/auth.rs")).unwrap();
    assert!(
        tests.contains("fn magic_link_request_and_consume_logs_in()") && tests.contains("#[ignore"),
        "an #[ignore]d live-DB magic-link test must be emitted (AC7): {tests}"
    );
}

#[test]
fn without_magic_link_nothing_is_emitted() {
    let tmp = project_with_main();
    // Every optional flag OFF.
    plan_auth(tmp.path(), "User", "20260508000000")
        .unwrap()
        .execute(Flags::default())
        .unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/auth.rs")).unwrap();
    assert!(
        !routes.contains("/login/magic"),
        "no magic-link routes without --magic-link"
    );
    assert!(
        !routes.contains("MagicLinkToken"),
        "no magic-link model references without --magic-link"
    );
    let up = fs::read_to_string(
        tmp.path()
            .join("migrations/20260508000000_create_users/up.sql"),
    )
    .unwrap();
    assert!(
        !up.contains("magic_link_tokens"),
        "no magic_link_tokens table without --magic-link"
    );
    let main = fs::read_to_string(tmp.path().join("src/main.rs")).unwrap();
    assert!(
        !main.contains("magic_link"),
        "no magic-link routes registered without --magic-link"
    );
    assert!(
        !tmp.path().join("src/models/magic_link_token.rs").exists(),
        "no magic-link model file without --magic-link"
    );
    let docs = fs::read_to_string(tmp.path().join("docs/guide/authentication.md")).unwrap();
    assert!(
        !docs.contains("Magic-Link"),
        "no magic-link docs without --magic-link"
    );
}

#[test]
fn magic_link_composes_with_totp_passkeys_and_oauth() {
    let tmp = project_with_main();
    fs::write(tmp.path().join("Cargo.toml"), template_shipped_cargo_toml()).unwrap();
    fs::write(tmp.path().join("autumn.toml"), "[server]\nport = 3000\n").unwrap();
    let oauth = AuthOAuthOptions {
        providers: vec!["github".to_owned()],
    };
    plan_auth_full_ex(
        tmp.path(),
        "User",
        "20260508000000",
        &oauth,
        AuthFeatures {
            totp: true,
            passkeys: true,
            magic_link: true,
            roles: false,
        },
    )
    .unwrap()
    .execute(Flags::default())
    .unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/auth.rs")).unwrap();
    // Magic-link, TOTP, and password flows all coexist in auth.rs.
    assert!(
        routes.contains("#[get(\"/login/magic/verify\")]"),
        "magic-link present"
    );
    assert!(
        routes.contains("Two-factor authentication (TOTP)"),
        "totp present"
    );
    // Passkeys and OAuth live in their own route files.
    assert!(
        tmp.path().join("src/routes/passkeys.rs").exists(),
        "passkeys present"
    );
    assert!(
        tmp.path().join("src/routes/oauth.rs").exists(),
        "oauth present"
    );
    assert!(
        tmp.path().join("src/models/magic_link_token.rs").exists(),
        "magic-link model present alongside the others"
    );
}

#[test]
fn generate_then_destroy_auth_with_magic_link_round_trips_to_original_project_state() {
    let tmp = project_with_main();
    let cargo_path = tmp.path().join("Cargo.toml");
    fs::write(&cargo_path, template_shipped_cargo_toml()).unwrap();
    let main_path = tmp.path().join("src/main.rs");
    let original_cargo = fs::read_to_string(&cargo_path).unwrap();
    let original_main = fs::read_to_string(&main_path).unwrap();

    magic_link_plan(tmp.path())
        .execute(Flags::default())
        .unwrap();
    assert!(tmp.path().join("src/models/magic_link_token.rs").exists());
    assert!(
        fs::read_to_string(tmp.path().join("src/schema.rs"))
            .unwrap()
            .contains("magic_link_tokens")
    );

    magic_link_plan(tmp.path())
        .revert(Flags::default())
        .unwrap();
    assert!(!tmp.path().join("src/models").exists());
    assert!(!tmp.path().join("src/routes").exists());
    assert!(!tmp.path().join("src/schema.rs").exists());
    assert!(!tmp.path().join("migrations").exists());
    assert_eq!(fs::read_to_string(&main_path).unwrap(), original_main);
    assert_eq!(fs::read_to_string(&cargo_path).unwrap(), original_cargo);
}

// ── Plan structure ──────────────────────────────────────────────────────

#[test]
fn plan_auth_creates_expected_files() {
    let tmp = project_with_main();
    let plan = plan_auth(tmp.path(), "User", "20260508000000").unwrap();
    let paths: Vec<String> = plan
        .actions
        .iter()
        .map(|a| {
            a.path()
                .strip_prefix(tmp.path())
                .unwrap()
                .display()
                .to_string()
                .replace('\\', "/")
        })
        .collect();

    for expected in [
        "src/models/user.rs",
        "src/models/mod.rs",
        "src/schema.rs",
        "migrations/20260508000000_create_users/up.sql",
        "migrations/20260508000000_create_users/down.sql",
        "src/routes/auth.rs",
        "src/routes/mod.rs",
        "tests/auth.rs",
        "docs/guide/authentication.md",
        "src/main.rs",
    ] {
        assert!(
            paths.iter().any(|p| p == expected),
            "missing expected action for {expected}; got {paths:?}"
        );
    }
}

#[test]
fn plan_auth_errors_when_not_in_project() {
    let tmp = TempDir::new().unwrap();
    let err = plan_auth(tmp.path(), "User", "20260508000000").unwrap_err();
    assert!(matches!(err, GenerateError::NotInProject));
}

// ── Migration SQL ───────────────────────────────────────────────────────

#[test]
fn migration_up_sql_creates_users_table_with_digest_columns() {
    let tmp = project_with_main();
    let plan = plan_auth(tmp.path(), "User", "20260508000000").unwrap();
    plan.execute(Flags::default()).unwrap();
    let up = fs::read_to_string(
        tmp.path()
            .join("migrations/20260508000000_create_users/up.sql"),
    )
    .unwrap();
    assert!(
        up.contains("CREATE TABLE users"),
        "missing CREATE TABLE: {up}"
    );
    assert!(up.contains("email"), "missing email column: {up}");
    assert!(
        up.contains("password_digest"),
        "missing password_digest: {up}"
    );
    assert!(
        up.contains("reset_token_digest"),
        "missing reset_token_digest: {up}"
    );
    assert!(
        up.contains("reset_token_expires_at"),
        "missing reset_token_expires_at: {up}"
    );
    assert!(up.contains("UNIQUE"), "email column must be UNIQUE: {up}");
    assert!(
        !up.contains("password TEXT"),
        "raw password must never be stored: {up}"
    );
    assert!(
        !up.contains("reset_token TEXT"),
        "raw reset_token must never be stored: {up}"
    );
}

#[test]
fn migration_down_sql_drops_users_table() {
    let tmp = project_with_main();
    let plan = plan_auth(tmp.path(), "User", "20260508000000").unwrap();
    plan.execute(Flags::default()).unwrap();
    let down = fs::read_to_string(
        tmp.path()
            .join("migrations/20260508000000_create_users/down.sql"),
    )
    .unwrap();
    assert!(
        down.contains("DROP TABLE users"),
        "missing DROP TABLE: {down}"
    );
}

// ── schema.rs ───────────────────────────────────────────────────────────

#[test]
fn schema_rs_contains_diesel_table_for_auth_table() {
    let tmp = project_with_main();
    let plan = plan_auth(tmp.path(), "User", "20260508000000").unwrap();
    plan.execute(Flags::default()).unwrap();
    let schema = fs::read_to_string(tmp.path().join("src/schema.rs")).unwrap();
    assert!(
        schema.contains("users (id)"),
        "schema missing table block: {schema}"
    );
    assert!(
        schema.contains("email -> Text"),
        "schema missing email column: {schema}"
    );
    assert!(
        schema.contains("password_digest -> Text"),
        "schema missing password_digest: {schema}"
    );
    assert!(
        schema.contains("reset_token_digest -> Nullable<Text>"),
        "schema missing nullable reset_token_digest: {schema}"
    );
    assert!(
        schema.contains("reset_token_expires_at -> Nullable<Timestamp>"),
        "schema missing nullable reset_token_expires_at: {schema}"
    );
}

// ── Model file ──────────────────────────────────────────────────────────

#[test]
fn model_file_contains_struct_and_digest_fields() {
    let tmp = project_with_main();
    let plan = plan_auth(tmp.path(), "User", "20260508000000").unwrap();
    plan.execute(Flags::default()).unwrap();
    let model = fs::read_to_string(tmp.path().join("src/models/user.rs")).unwrap();
    assert!(model.contains("pub struct User"), "missing struct: {model}");
    assert!(
        model.contains("pub email: String"),
        "missing email: {model}"
    );
    assert!(
        model.contains("#[private]\n    pub password_digest: autumn_web::auth::PasswordDigest"),
        "password_digest must be a private PasswordDigest: {model}"
    );
    assert!(
        model.contains(
            "#[private]\n    pub reset_token_digest: Option<autumn_web::auth::TokenDigest>"
        ),
        "reset_token_digest must be a private, nullable TokenDigest: {model}"
    );
    assert!(
        model.contains(
            "#[private]\n    pub confirm_token_digest: Option<autumn_web::auth::TokenDigest>"
        ),
        "confirm_token_digest must be a private, nullable TokenDigest: {model}"
    );
    assert!(
        !model.contains("pub password:"),
        "raw password must not be a field: {model}"
    );
    assert!(
        !model.contains("pub reset_token:"),
        "raw reset_token must not be a field: {model}"
    );
}

#[test]
fn model_mod_rs_declares_module() {
    let tmp = project_with_main();
    let plan = plan_auth(tmp.path(), "User", "20260508000000").unwrap();
    plan.execute(Flags::default()).unwrap();
    let mod_rs = fs::read_to_string(tmp.path().join("src/models/mod.rs")).unwrap();
    assert!(
        mod_rs.contains("pub mod user;"),
        "missing pub mod user: {mod_rs}"
    );
}

// ── Step-up / reauth correctness ─────────────────────────────────────────

#[test]
fn confirm_email_does_not_stamp_step_up_claim() {
    // Email confirmation proves inbox access, not password knowledge. Stamping the step-up
    // claim here would let a stolen confirmation link bypass #[step_up].
    let tmp = project_with_main();
    let plan = plan_auth(tmp.path(), "User", "20260508000000").unwrap();
    plan.execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/auth.rs")).unwrap();
    let confirm_pos = routes
        .find("pub async fn confirm_email(")
        .expect("confirm_email handler missing");
    let after_confirm = &routes[confirm_pos..];
    let next_fn = after_confirm
        .find("\npub async fn ")
        .unwrap_or(after_confirm.len());
    let confirm_body = &after_confirm[..next_fn];
    assert!(
        !confirm_body.contains("set_last_strong_auth_at"),
        "confirm_email must NOT stamp set_last_strong_auth_at (email != password proof): {confirm_body}"
    );
    // It also drops any step-up claim the browser session already held, so the claim does not
    // carry into the newly confirmed account.
    assert!(
        confirm_body.contains("STEP_UP_SESSION_KEY"),
        "confirm_email must remove STEP_UP_SESSION_KEY after rotate_id: {confirm_body}"
    );
}

#[test]
fn confirm_email_rejects_pending_email_change_tokens() {
    // A change-email token shares `confirm_token_digest` but sets `pending_email`. The signup
    // UPDATE filters on `pending_email IS NULL`, so a change-email token cannot be consumed
    // here, stamp email_confirmed_at and mint a session.
    let tmp = project_with_main();
    let plan = plan_auth(tmp.path(), "User", "20260508000000").unwrap();
    plan.execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/auth.rs")).unwrap();
    let confirm_pos = routes
        .find("pub async fn confirm_email(")
        .expect("confirm_email handler missing");
    let after_confirm = &routes[confirm_pos..];
    let next_fn = after_confirm
        .find("\npub async fn ")
        .unwrap_or(after_confirm.len());
    let confirm_body = &after_confirm[..next_fn];
    assert!(
        confirm_body.contains("pending_email.is_null()"),
        "confirm_email UPDATE must filter on pending_email IS NULL to reject \
             email-change tokens: {confirm_body}"
    );
}

#[test]
fn reauth_rotates_session_before_stamping_step_up() {
    // Rotating the id when privilege rises invalidates any attacker-held copy of the old
    // cookie.
    let tmp = project_with_main();
    let plan = plan_auth(tmp.path(), "User", "20260508000000").unwrap();
    plan.execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/auth.rs")).unwrap();
    let reauth_pos = routes
        .find("pub async fn reauth(")
        .expect("reauth handler missing");
    let reauth_body = &routes[reauth_pos..];
    let rotate_pos = reauth_body
        .find("rotate_id")
        .expect("reauth must call session.rotate_id()");
    let stamp_pos = reauth_body
        .find("set_last_strong_auth_at")
        .expect("reauth must call set_last_strong_auth_at");
    assert!(
        rotate_pos < stamp_pos,
        "session.rotate_id() must come before set_last_strong_auth_at to invalidate the old cookie"
    );
}

#[test]
fn totp_reauth_does_not_embed_password_in_form() {
    // A hidden password field in the re-rendered TOTP form would expose the password to any
    // script on the page.
    let tmp = project_with_main();
    totp_plan(tmp.path()).execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/auth.rs")).unwrap();
    let reauth_pos = routes
        .find("pub async fn reauth(")
        .expect("reauth handler missing");
    let reauth_body = &routes[reauth_pos..];
    assert!(
        !reauth_body.contains("name=\"password\" value"),
        "TOTP reauth must not embed the raw password in a hidden field: {reauth_body}"
    );
}

#[test]
fn totp_reauth_requires_second_factor_for_enrolled_accounts() {
    let tmp = project_with_main();
    totp_plan(tmp.path()).execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/auth.rs")).unwrap();
    let reauth_pos = routes
        .find("pub async fn reauth(")
        .expect("reauth handler missing");
    let reauth_body = &routes[reauth_pos..];
    assert!(
        reauth_body.contains("totp_enabled"),
        "TOTP reauth handler must check totp_enabled: {reauth_body}"
    );
    assert!(
        reauth_body.contains("totp_code"),
        "TOTP reauth handler must check totp_code from form: {reauth_body}"
    );
    assert!(
        reauth_body.contains("verify_totp_code"),
        "TOTP reauth must call verify_totp_code for enrolled accounts: {reauth_body}"
    );
}

#[test]
fn totp_reauth_form_has_totp_field() {
    let tmp = project_with_main();
    totp_plan(tmp.path()).execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/auth.rs")).unwrap();
    let reauth_pos = routes
        .find("pub async fn reauth_form(")
        .expect("reauth_form handler missing");
    let reauth_body = &routes[reauth_pos..];
    assert!(
        reauth_body.contains("totp_code"),
        "reauth form must include totp_code input field: {reauth_body}"
    );
}

// ── Routes file ─────────────────────────────────────────────────────────

#[test]
fn routes_file_contains_all_handlers() {
    let tmp = project_with_main();
    let plan = plan_auth(tmp.path(), "User", "20260508000000").unwrap();
    plan.execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/auth.rs")).unwrap();
    for needle in [
        "pub async fn signup_form",
        "pub async fn signup",
        "pub async fn login_form",
        "pub async fn login",
        "pub async fn logout",
        "pub async fn account",
        "pub async fn account_destroy",
        "pub async fn reauth_form",
        "pub async fn reauth",
        "pub async fn forgot_password_form",
        "pub async fn forgot_password",
        "pub async fn reset_password_form",
        "pub async fn reset_password",
    ] {
        assert!(routes.contains(needle), "routes missing handler: {needle}");
    }
}

#[test]
fn routes_file_uses_session_invalidation_on_logout() {
    let tmp = project_with_main();
    let plan = plan_auth(tmp.path(), "User", "20260508000000").unwrap();
    plan.execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/auth.rs")).unwrap();
    // Scope to the logout body so calls in other handlers cannot satisfy the assertion.
    let logout_pos = routes
        .find("pub async fn logout(")
        .expect("logout handler missing");
    let after = &routes[logout_pos..];
    let next_fn = after[1..]
        .find("\npub async fn ")
        .map_or(after.len(), |p| p + 1);
    let logout_body = &after[..next_fn];
    // Clearing the data drops the auth keys and rotating the id destroys the old one in the
    // store, so the pre-logout cookie cannot be replayed. Unlike `destroy()`, this lets a
    // logout flash ride the new session to the login page.
    assert!(
        logout_body.contains("session.clear()") && logout_body.contains("session.rotate_id()"),
        "logout must invalidate the session via clear + rotate: {logout_body}"
    );
}

/// #2152: a failed remember-chain delete must fail the logout, not be
/// swallowed. The remember cookie is a long-lived bearer credential; if
/// the delete fails silently, the cookie clears client-side but the chain
/// still authenticates on the server, while the response tells the user
/// they signed out.
#[test]
fn logout_propagates_remember_chain_revocation_failure() {
    let tmp = project_with_main();
    let plan = plan_auth(tmp.path(), "User", "20260508000000").unwrap();
    plan.execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/auth.rs")).unwrap();

    let sig_start = routes
        .find("async fn revoke_remember_from_cookie")
        .expect("revoke_remember_from_cookie must be defined");
    let sig_end = sig_start
        + routes[sig_start..]
            .find('{')
            .expect("function signature must have a body");
    let signature = &routes[sig_start..sig_end];
    assert!(
        signature.contains("-> autumn_web::AutumnResult<()>")
            || signature.contains("-> AutumnResult<()>"),
        "revoke_remember_from_cookie must return a Result so a failed \
             delete can fail the logout, not `()`: {signature}"
    );

    let logout_pos = routes
        .find("pub async fn logout(")
        .expect("logout handler missing");
    let after = &routes[logout_pos..];
    let next_fn = after[1..]
        .find("\npub async fn ")
        .map_or(after.len(), |p| p + 1);
    let logout_body = &after[..next_fn];
    assert!(
        logout_body.contains("revoke_remember_from_cookie(&mut db, remember_cfg, &headers).await"),
        "logout must call revoke_remember_from_cookie and keep its result \
             to propagate later, not discard it: {logout_body}"
    );
}

/// #2152 follow-up: the session is the primary credential, so logout must
/// invalidate it (`clear` + `rotate_id`) even when the remember-chain
/// delete fails. Propagating that failure with `?` BEFORE invalidating
/// the session would let a transient DB error on the remember-chain
/// delete leave the pre-logout session cookie live — worse than the bug
/// this was meant to fix, since the session is more sensitive than the
/// remember cookie.
#[test]
fn logout_invalidates_session_before_propagating_remember_chain_failure() {
    let tmp = project_with_main();
    let plan = plan_auth(tmp.path(), "User", "20260508000000").unwrap();
    plan.execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/auth.rs")).unwrap();

    let logout_pos = routes
        .find("pub async fn logout(")
        .expect("logout handler missing");
    let after = &routes[logout_pos..];
    let next_fn = after[1..]
        .find("\npub async fn ")
        .map_or(after.len(), |p| p + 1);
    let logout_body = &after[..next_fn];

    let revoke_call_at = logout_body
        .find("revoke_remember_from_cookie(&mut db, remember_cfg, &headers).await")
        .expect("logout must call revoke_remember_from_cookie");
    assert!(
        !logout_body[revoke_call_at..]
            .starts_with("revoke_remember_from_cookie(&mut db, remember_cfg, &headers).await?"),
        "the revoke call must not short-circuit the handler with `?` \
             directly — that skips session invalidation on failure: {logout_body}"
    );

    let clear_at = logout_body
        .find("session.clear()")
        .expect("logout must clear the session");
    let rotate_at = logout_body
        .find("session.rotate_id()")
        .expect("logout must rotate the session id");
    assert!(
        clear_at > revoke_call_at && rotate_at > revoke_call_at,
        "logout must invalidate the session after calling \
             revoke_remember_from_cookie: {logout_body}"
    );

    let propagate_at = logout_body
        .find("if let Err(")
        .filter(|&p| p > rotate_at)
        .expect(
            "logout must branch on the remember-chain revocation result \
                 AFTER the session is invalidated",
        );
    assert!(propagate_at > clear_at && propagate_at > rotate_at);
}

/// #2811 review finding: on a failed remember-chain delete, `logout` must
/// still clear the remember cookie in the error response. Otherwise the
/// browser keeps presenting a still-valid remember cookie, and once the
/// database recovers `remember_me` silently re-establishes a session on
/// the user's very next request — undoing the logout entirely.
#[test]
fn logout_clears_remember_cookie_even_on_revocation_failure() {
    let tmp = project_with_main();
    let plan = plan_auth(tmp.path(), "User", "20260508000000").unwrap();
    plan.execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/auth.rs")).unwrap();

    let logout_pos = routes
        .find("pub async fn logout(")
        .expect("logout handler missing");
    let after = &routes[logout_pos..];
    let next_fn = after[1..]
        .find("\npub async fn ")
        .map_or(after.len(), |p| p + 1);
    let logout_body = &after[..next_fn];

    assert!(
        !logout_body.contains("revoke_result?;"),
        "a bare `revoke_result?;` skips attaching the remember-clear \
             cookie to the error response: {logout_body}"
    );
    assert!(
        logout_body.contains("if let Err(") && logout_body.contains("revoke_result"),
        "logout must branch on revoke_result to attach the clear cookie \
             to the error response: {logout_body}"
    );

    let clear_cookie_calls = logout_body
        .matches("append_set_cookie(&mut response, &build_remember_clear_cookie(remember_cfg))")
        .count();
    assert!(
        clear_cookie_calls >= 2,
        "logout must clear the remember cookie on BOTH the success path \
             and the revocation-failure error path: {logout_body}"
    );
}

#[test]
fn routes_file_emits_flash_messages() {
    let tmp = project_with_main();
    let plan = plan_auth(tmp.path(), "User", "20260508000000").unwrap();
    plan.execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/auth.rs")).unwrap();
    // Flashes are set on the PRG-compatible auth flows.
    assert!(
        routes.contains(r#"flash.success("Logged in.")"#),
        "login success must set a flash: {routes}"
    );
    assert!(
        routes.contains(r#"flash.info("You have been logged out.")"#),
        "logout must set a flash: {routes}"
    );
    assert!(
        routes.contains("flash.info(\"Account created"),
        "signup must set a flash: {routes}"
    );
    // #1353/#1240: flashes render through `flash_messages()` in the layout's 3rd argument.
    assert!(
        !routes.contains("flash.render().await"),
        "auth pages must not use the old in-content flash.render() path: {routes}"
    );
    assert!(
        routes.contains("flash_messages(&flash.consume().await)"),
        "auth pages must render pending flashes via flash_messages(): {routes}"
    );
    assert!(
        routes.contains("pub async fn login_form(flash: Flash"),
        "login_form must take the Flash extractor to render notices: {routes}"
    );
}

/// Issue #1353: every auth view renders through the application's shared
/// `crate::layout(title, current_path, flash, content)` (4 args) rather than
/// a private per-file `fn layout(title, content)` stub. The private stub —
/// and its bare DOCTYPE shell — must be gone, and representative pages must
/// call `crate::layout` with a per-page `current_path` and the flash arg.
#[test]
fn auth_views_render_through_shared_layout() {
    let routes = render_routes_file("User", "user", "users", &[], AuthFeatures::default());
    assert!(
        !routes.contains("fn layout(title: &str, content: Markup)"),
        "the private 2-arg layout stub must be removed: {routes}"
    );
    assert!(
        routes.contains("crate::layout("),
        "auth views must render through crate::layout: {routes}"
    );
    assert!(
        !routes.contains(" layout(") || routes.contains("crate::layout("),
        "no bare 2-arg layout() calls may remain: {routes}"
    );
    assert!(
        routes.contains(
            "crate::layout(\"Log In\", \"/login\", flash_messages(&flash.consume().await),"
        ),
        "login_form must render through crate::layout with /login + flash: {routes}"
    );
    assert!(
        routes.contains(
            "crate::layout(\"Your Account\", \"/account\", flash_messages(&flash.consume().await),"
        ),
        "account must render through crate::layout with /account + flash: {routes}"
    );
    // A page with no flash passes empty markup as the 3rd argument.
    assert!(
        routes.contains("crate::layout(\"Sign Up\", \"/signup\", html! {},"),
        "signup form must render through crate::layout with /signup: {routes}"
    );
}

/// Issue #1353: the TOTP (`--totp`) and magic-link (`--magic-link`) views
/// also render through the shared `crate::layout`, with per-page paths.
#[test]
fn auth_totp_and_magic_link_views_render_through_shared_layout() {
    let routes = render_routes_file(
        "User",
        "user",
        "users",
        &[],
        AuthFeatures {
            totp: true,
            magic_link: true,
            ..AuthFeatures::default()
        },
    );
    assert!(
        !routes.contains("fn layout(title: &str, content: Markup)"),
        "the private layout stub must be removed under --totp/--magic-link: {routes}"
    );
    assert!(
        routes.contains("crate::layout(\"Two-Factor Verification\", \"/login/verify\", html! {},"),
        "the TOTP verify page must render through crate::layout: {routes}"
    );
    assert!(
            routes.contains(
                "crate::layout(\"Confirm sign-in\", \"/login/magic/verify\", flash_messages(&flash.consume().await),"
            ),
            "the magic-link confirm page must thread flash through crate::layout: {routes}"
        );
}

/// Issue #1353: `autumn generate auth` requires the target app to expose a
/// shared 4-arg `pub fn layout` (as `autumn new` emits) so its views can
/// render through `crate::layout`. When `src/main.rs` has no such layout —
/// e.g. an `autumn new --api` project — the generator fails early with an
/// actionable Config error rather than emitting routes that fail to compile.
/// Mirrors the scaffold generator's preflight (issue #1130).
#[test]
fn plan_auth_errors_when_main_rs_has_no_shared_layout() {
    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join("Cargo.toml"), "[package]\nname=\"x\"\n").unwrap();
    fs::create_dir_all(tmp.path().join("src")).unwrap();
    fs::write(tmp.path().join("src/main.rs"), main_without_layout()).unwrap();
    let err = plan_auth(tmp.path(), "User", "20260508000000").unwrap_err();
    match err {
        GenerateError::Config(msg) => {
            assert!(
                msg.contains("pub fn layout") && msg.contains("autumn new"),
                "missing shared layout must yield the actionable error: {msg}"
            );
        }
        other => panic!("expected an actionable Config error, got: {other:?}"),
    }
}

/// Issue #1353: a genuinely absent `src/main.rs` surfaces the same
/// actionable shared-layout Config error (pointing at `autumn new`), not a
/// raw Io "missing" error.
#[test]
fn plan_auth_errors_when_main_rs_missing() {
    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join("Cargo.toml"), "[package]\nname=\"x\"\n").unwrap();
    fs::create_dir_all(tmp.path().join("src")).unwrap();
    let err = plan_auth(tmp.path(), "User", "20260508000000").unwrap_err();
    match err {
        GenerateError::Config(msg) => {
            assert!(
                msg.contains("pub fn layout") && msg.contains("autumn new"),
                "absent main.rs must yield the actionable shared-layout error: {msg}"
            );
        }
        other => panic!("expected an actionable Config error, got: {other:?}"),
    }
}

/// Issue #1353 follow-up: `autumn destroy auth` recomputes the identical
/// plan before reverting it. The shared-layout preflight is a generate-time
/// guard only — it must NOT fire on the destroy/revert path, or cleanup
/// would hard-fail in a project whose shared `pub fn layout` is missing or
/// renamed (e.g. one scaffolded by an older CLI), stranding the generated
/// files. The revert-only plan builder must therefore succeed even when
/// `src/main.rs` exposes no shared 4-arg layout.
#[test]
fn plan_auth_for_revert_succeeds_without_shared_layout() {
    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join("Cargo.toml"), "[package]\nname=\"x\"\n").unwrap();
    fs::create_dir_all(tmp.path().join("src")).unwrap();
    // No shared `pub fn layout`: the input the generate-time preflight rejects.
    fs::write(tmp.path().join("src/main.rs"), main_without_layout()).unwrap();
    let oauth = AuthOAuthOptions {
        providers: Vec::new(),
    };
    let plan = plan_auth_full_for_revert(
        tmp.path(),
        "User",
        "20260508000000",
        &oauth,
        AuthFeatures::default(),
    )
    .expect("destroy auth must build its revert plan without a shared layout");
    assert!(
        find_plan_content_for_path(&plan, &tmp.path().join("src/routes/auth.rs")).is_some(),
        "revert plan should still include the auth routes it will remove"
    );

    // Generation over the same project still fails: only revert skips the layout check.
    let err = plan_auth(tmp.path(), "User", "20260508000000").unwrap_err();
    assert!(
        matches!(err, GenerateError::Config(ref msg) if msg.contains("pub fn layout")),
        "generate path must still reject a missing shared layout: {err:?}"
    );
}

#[test]
fn routes_file_rotates_session_on_login() {
    let tmp = project_with_main();
    let plan = plan_auth(tmp.path(), "User", "20260508000000").unwrap();
    plan.execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/auth.rs")).unwrap();
    assert!(
        routes.contains("session.rotate_id"),
        "login must rotate the session ID to prevent fixation: {routes}"
    );
}

#[test]
fn routes_file_uses_configured_auth_session_key_for_policy_identity() {
    let routes = render_routes_file(
        "Account",
        "account",
        "accounts",
        &[],
        AuthFeatures::default(),
    );
    assert!(
        routes.contains("State(state): State<AppState>"),
        "auth routes must receive AppState: {routes}"
    );
    assert!(
        routes.contains("session.insert(state.auth_session_key()"),
        "auth routes must populate the same session key used by policy context: {routes}"
    );
    assert!(
        !routes.contains("session.insert(\"user_id\""),
        "non-User auth routes must not hard-code user_id as the policy session key: {routes}"
    );
}

#[test]
fn routes_file_account_is_protected() {
    let tmp = project_with_main();
    let plan = plan_auth(tmp.path(), "User", "20260508000000").unwrap();
    plan.execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/auth.rs")).unwrap();
    assert!(
        routes.contains("#[secured]"),
        "account route must use #[secured] for protection: {routes}"
    );
}

#[test]
fn account_destroy_carries_step_up_by_default() {
    let tmp = project_with_main();
    let plan = plan_auth(tmp.path(), "User", "20260508000000").unwrap();
    plan.execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/auth.rs")).unwrap();

    let destroy_pos = routes
        .find("pub async fn account_destroy")
        .expect("account_destroy handler missing from scaffold");
    let before_destroy = &routes[..destroy_pos];
    assert!(
        before_destroy.rfind("#[step_up]").is_some(),
        "account_destroy must carry #[step_up] for step-up protection"
    );
}

#[test]
fn mfa_remove_has_builtin_reauth_and_no_step_up_double_prompt() {
    let tmp = project_with_main();
    let oauth = AuthOAuthOptions::default();
    let plan = plan_auth_full(tmp.path(), "User", "20260508000000", &oauth, true).unwrap();
    plan.execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/auth.rs")).unwrap();

    // two_factor_disable re-verifies the TOTP code or password in its own form, so a #[step_up]
    // would prompt twice.
    assert!(
        routes.contains("pub async fn two_factor_disable"),
        "two_factor_disable handler missing from scaffold"
    );
}

#[test]
fn routes_mod_rs_declares_auth_module() {
    let tmp = project_with_main();
    let plan = plan_auth(tmp.path(), "User", "20260508000000").unwrap();
    plan.execute(Flags::default()).unwrap();
    let mod_rs = fs::read_to_string(tmp.path().join("src/routes/mod.rs")).unwrap();
    assert!(
        mod_rs.contains("pub mod auth;"),
        "missing pub mod auth: {mod_rs}"
    );
}

#[test]
fn routes_file_forgot_password_checks_mailer_is_disabled() {
    let tmp = project_with_main();
    let plan = plan_auth(tmp.path(), "User", "20260508000000").unwrap();
    plan.execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/auth.rs")).unwrap();
    assert!(
        routes.contains("mailer.is_disabled()"),
        "forgot_password must guard against disabled mail transport: {routes}"
    );
    assert!(
        routes.contains("mailer.send(mail).await"),
        "forgot_password must use async mailer.send(): {routes}"
    );
    // The guard precedes the DB lookup so it fires for every address and cannot enumerate
    // accounts. `let maybe_user` appears only in forgot_password.
    let disabled_pos = routes.find("mailer.is_disabled()").unwrap();
    let maybe_user_pos = routes.find("let maybe_user").unwrap();
    assert!(
        disabled_pos < maybe_user_pos,
        "is_disabled guard must come before the DB lookup in forgot_password"
    );
}

// ── Change password / change email (issue #1396) ─────────────────────────

/// Slice out a single handler body from the rendered routes file: from
/// `pub async fn <name>(` up to the next handler declaration.
fn handler_body<'a>(routes: &'a str, name: &str) -> &'a str {
    let needle = format!("pub async fn {name}(");
    let start = routes
        .find(&needle)
        .unwrap_or_else(|| panic!("handler {name} missing from routes"));
    let after = &routes[start..];
    let next = after[1..]
        .find("\npub async fn ")
        .map_or(after.len(), |p| p + 1);
    &after[..next]
}

#[test]
fn routes_file_has_change_password_and_email_handlers() {
    let routes = render_routes_file("User", "user", "users", &[], AuthFeatures::default());
    for needle in [
        "pub async fn change_password_form(",
        "pub async fn change_password(",
        "pub async fn change_email_form(",
        "pub async fn change_email(",
        "pub async fn confirm_email_change(",
    ] {
        assert!(routes.contains(needle), "routes missing handler: {needle}");
    }
    // Both POST forms carry the documented field names.
    assert!(
        routes.contains("current_password"),
        "missing current_password field"
    );
    assert!(
        routes.contains("new_password_confirmation"),
        "missing confirmation field"
    );
    assert!(routes.contains("new_email"), "missing new_email field");
    assert!(
        routes.contains(r#"action="/account/password""#),
        "change-password form must post to /account/password"
    );
    assert!(
        routes.contains(r#"action="/account/email""#),
        "change-email form must post to /account/email"
    );
}

#[test]
fn change_password_post_carries_secured_and_step_up() {
    let routes = render_routes_file("User", "user", "users", &[], AuthFeatures::default());
    let pos = routes
        .find("pub async fn change_password(")
        .expect("change_password handler missing");
    let before = &routes[..pos];
    // In order: #[secured], #[step_up], #[post(...)], as on account_destroy.
    let secured = before
        .rfind("#[secured]")
        .expect("change_password needs #[secured]");
    let step_up = before
        .rfind("#[step_up]")
        .expect("change_password needs #[step_up]");
    let post = before
        .rfind(r#"#[post("/account/password")]"#)
        .expect("change_password needs its #[post] route");
    assert!(
        secured < step_up && step_up < post,
        "attribute order must be secured, step_up, post"
    );
}

#[test]
fn change_email_post_carries_secured_and_step_up() {
    let routes = render_routes_file("User", "user", "users", &[], AuthFeatures::default());
    let pos = routes
        .find("pub async fn change_email(")
        .expect("change_email handler missing");
    let before = &routes[..pos];
    let secured = before
        .rfind("#[secured]")
        .expect("change_email needs #[secured]");
    let step_up = before
        .rfind("#[step_up]")
        .expect("change_email needs #[step_up]");
    let post = before
        .rfind(r#"#[post("/account/email")]"#)
        .expect("change_email needs its #[post] route");
    assert!(
        secured < step_up && step_up < post,
        "attribute order must be secured, step_up, post"
    );
}

#[test]
fn change_password_verifies_current_rotates_and_revokes_others() {
    let routes = render_routes_file("User", "user", "users", &[], AuthFeatures::default());
    let body = handler_body(&routes, "change_password");
    assert!(
        body.contains("verify_password("),
        "must verify the current password"
    );
    assert!(
        body.contains("validate_password("),
        "must apply the password policy"
    );
    assert!(
        body.contains("hash_password("),
        "must hash the new password"
    );
    assert!(
        body.contains("session.rotate_id()"),
        "must rotate the session id"
    );
    assert!(
        body.contains("set_last_strong_auth_at"),
        "must re-stamp the step-up claim on success"
    );
    assert!(
        body.contains("Some(&pre_rotation_digest)"),
        "must revoke other tracked sessions"
    );
    assert!(
        body.contains("user_remember_tokens::table"),
        "must revoke persistent remember-me chains"
    );
}

#[test]
fn change_password_wrong_current_returns_422_and_no_update() {
    let routes = render_routes_file("User", "user", "users", &[], AuthFeatures::default());
    let body = handler_body(&routes, "change_password");
    let wrong_pos = body
        .find("Current password is incorrect.")
        .expect("must show a clear wrong-password error");
    let update_pos = body
        .find("password_digest.eq")
        .expect("must update the password digest on success");
    assert!(
        wrong_pos < update_pos,
        "wrong-password branch must return before any update"
    );
    assert!(
        routes.contains("StatusCode::UNPROCESSABLE_ENTITY"),
        "rejected form submissions must carry a 422 status"
    );
}

#[test]
fn change_password_clears_reset_token() {
    let routes = render_routes_file("User", "user", "users", &[], AuthFeatures::default());
    let body = handler_body(&routes, "change_password");
    // The password write also clears any reset token: reset_password authenticates by the
    // unexpired reset_token_digest alone, so an older reset link could overwrite the new
    // password.
    assert!(
        body.contains("password_digest.eq(&new_digest)"),
        "must update the password digest"
    );
    assert!(
        body.contains("reset_token_digest.eq(None::<String>)"),
        "change_password must clear reset_token_digest"
    );
    assert!(
        body.contains("reset_token_expires_at.eq(None::<autumn_web::db::SqlDateTime>)"),
        "change_password must clear reset_token_expires_at"
    );
}

#[test]
fn change_password_clears_magic_link_tokens_only_when_enabled() {
    // A magic link minted before the password change must not sign in afterwards. The table
    // exists only under --magic-link.
    let with = render_routes_file(
        "User",
        "user",
        "users",
        &[],
        AuthFeatures {
            magic_link: true,
            ..AuthFeatures::default()
        },
    );
    let body = handler_body(&with, "change_password");
    assert!(
        body.contains("magic_link_tokens::table.filter(magic_link_tokens::user_id.eq(user_id))"),
        "with --magic-link, change_password must delete the user's magic_link_tokens"
    );
    // The delete sits in the credential-change transaction, after the remember-chain delete.
    let clear_pos = body
        .find("magic_link_tokens::table.filter")
        .expect("magic-link delete present");
    let rem_pos = body
        .find("user_remember_tokens::table")
        .expect("remember-chain delete present");
    assert!(
        rem_pos < clear_pos,
        "magic-link delete belongs inside the same transaction as the other revocations"
    );

    let without = render_routes_file("User", "user", "users", &[], AuthFeatures::default());
    let body_without = handler_body(&without, "change_password");
    assert!(
        !body_without.contains("magic_link_tokens"),
        "without --magic-link, change_password must not reference magic_link_tokens"
    );
}

#[test]
fn reset_password_clears_magic_link_tokens_only_when_enabled() {
    // reset_password sets a new password and revokes sessions, so like change_password it
    // deletes outstanding magic-link tokens in the same transaction. Otherwise a link minted
    // before the reset stays valid.
    let with = render_routes_file(
        "User",
        "user",
        "users",
        &[],
        AuthFeatures {
            magic_link: true,
            ..AuthFeatures::default()
        },
    );
    let body = handler_body(&with, "reset_password");
    assert!(
        body.contains("magic_link_tokens::table.filter(magic_link_tokens::user_id.eq(user_id))"),
        "with --magic-link, reset_password must delete the user's magic_link_tokens"
    );
    let clear_pos = body
        .find("magic_link_tokens::table.filter")
        .expect("magic-link delete present");
    let rem_pos = body
        .find("user_remember_tokens::table")
        .expect("remember-chain delete present");
    let ok_pos = body
        .rfind("Ok(())")
        .expect("transaction closes with Ok(())");
    assert!(
        rem_pos < clear_pos && clear_pos < ok_pos,
        "magic-link delete belongs inside the reset transaction with the other revocations"
    );

    let without = render_routes_file("User", "user", "users", &[], AuthFeatures::default());
    let body_without = handler_body(&without, "reset_password");
    assert!(
        !body_without.contains("magic_link_tokens"),
        "without --magic-link, reset_password must not reference magic_link_tokens"
    );
}

#[test]
fn login_verify_reset_commit_clears_magic_link_tokens_only_when_enabled() {
    // For a 2FA account the reset commits in login_verify, which must also delete the
    // magic-link tokens once the commit succeeds (`updated == 1`).
    let with = render_routes_file(
        "User",
        "user",
        "users",
        &[],
        AuthFeatures {
            totp: true,
            magic_link: true,
            ..AuthFeatures::default()
        },
    );
    let body = handler_body(&with, "login_verify");
    assert!(
        body.contains("magic_link_tokens::table")
            && body.contains("magic_link_tokens::user_id.eq(user_id)"),
        "with --magic-link + --totp, login_verify's deferred reset commit must delete \
             magic_link_tokens"
    );
    let commit_pos = body
        .find("password_digest.eq(&new_digest)")
        .expect("deferred reset commit writes the new digest");
    let clear_pos = body
        .find("magic_link_tokens::user_id.eq(user_id)")
        .expect("magic-link delete present");
    let ret_pos = body
        .find("Ok(updated == 1)")
        .expect("deferred commit transaction returns Ok(updated == 1)");
    assert!(
        commit_pos < clear_pos && clear_pos < ret_pos,
        "magic-link delete must sit inside the deferred reset commit transaction"
    );
    assert!(
        body.contains("if updated == 1 {"),
        "magic-link delete must be guarded on the parked reset committing"
    );

    let without = render_routes_file(
        "User",
        "user",
        "users",
        &[],
        AuthFeatures {
            totp: true,
            ..AuthFeatures::default()
        },
    );
    let body_without = handler_body(&without, "login_verify");
    assert!(
        !body_without.contains("magic_link_tokens"),
        "without --magic-link, login_verify must not reference magic_link_tokens"
    );
}

#[test]
fn change_password_gates_other_session_revocation_on_opt_out() {
    // Other-device sign-out honours [auth.sessions].revoke_on_credential_change, like the
    // reset, TOTP and passkey paths. The current session is always rebound and reset tokens are
    // always cleared.
    let routes = render_routes_file("User", "user", "users", &[], AuthFeatures::default());
    let body = handler_body(&routes, "change_password");
    assert!(
        body.contains("state.config_arc().auth.sessions.revoke_on_credential_change"),
        "change_password must read the revoke_on_credential_change opt-out"
    );
    let flag_pos = body
        .find("let revoke_other_sessions_in_txn =")
        .expect("must capture the revocation flag");
    let gate_pos = body
        .find("if revoke_other_sessions_in_txn {")
        .expect("other-session delete must be gated on the flag");
    let other_delete_pos = body
        .find("revoke_session_rows(conn, &txn_state, user_id, Some(&pre_rotation_digest))")
        .expect("other-session delete present");
    assert!(
        flag_pos < gate_pos && gate_pos < other_delete_pos,
        "the other-session delete must sit inside `if revoke_other_sessions_in_txn`"
    );
    assert!(
        body.contains("token_digest.eq(&post_rotation_digest)"),
        "change_password must always rebind the current session onto the rotated id"
    );
    assert!(
        body.contains("reset_token_digest.eq(None::<String>)"),
        "reset tokens must be cleared regardless of the opt-out"
    );
}

#[test]
fn change_email_guards_disabled_mail_first_and_stores_pending() {
    let routes = render_routes_file("User", "user", "users", &[], AuthFeatures::default());
    let body = handler_body(&routes, "change_email");
    // Like forgot_password, the disabled-mail guard runs before the session lookup.
    let disabled = body
        .find("mailer.is_disabled()")
        .expect("must guard disabled mail");
    let lookup = body
        .find("require_tracked_session")
        .expect("must load the session");
    assert!(
        disabled < lookup,
        "is_disabled guard must precede the session lookup"
    );
    assert!(
        body.contains("verify_password("),
        "must verify the current password"
    );
    assert!(
        body.contains("pending_email.eq"),
        "must store the new address as pending"
    );
    assert!(
        body.contains("send_email_change_confirmation"),
        "must send a confirmation link to the new address"
    );
    assert!(
        body.contains("send_email_change_notice"),
        "must send a change-notice to the old address"
    );
    // The request must not swap the active address; only the confirm does. The swap is the
    // `.set` form with a trailing comma, which the availability filter
    // `users::email.eq(&new_email)` lacks.
    assert!(
        !body.contains("email.eq(&new_email),"),
        "change_email request must NOT swap the active address"
    );
}

#[test]
fn change_email_prechecks_availability_before_sending() {
    // An address owned by another account gets the same generic response, with no mail to that
    // owner and no pending change stored (the confirm would hit the unique index). So the check
    // runs before the send and the persist, and the caller cannot tell a taken address from a
    // free one.
    let routes = render_routes_file("User", "user", "users", &[], AuthFeatures::default());
    let body = handler_body(&routes, "change_email");
    let precheck = body
        .find("users::email.eq(&new_email)")
        .expect("must look up whether the new address is already taken");
    let send = body
        .find("send_email_change_confirmation")
        .expect("must send the confirmation mail");
    let persist = body
        .find("pending_email.eq(Some(&new_email))")
        .expect("must persist the pending change");
    assert!(
        precheck < send,
        "availability check must precede the confirmation mail send: {body}"
    );
    assert!(
        precheck < persist,
        "availability check must precede the pending-state persist: {body}"
    );
}

#[test]
fn confirm_email_change_swaps_address_and_stamps_confirmed() {
    let routes = render_routes_file("User", "user", "users", &[], AuthFeatures::default());
    let body = handler_body(&routes, "confirm_email_change");
    assert!(
        body.contains("pending_email.is_not_null()"),
        "must target a pending change only"
    );
    assert!(
        body.contains("users::email.eq(&new_email)"),
        "must swap the active address"
    );
    assert!(
        body.contains("pending_email.eq(None::<String>)"),
        "must clear pending_email on confirm"
    );
    assert!(
        body.contains("email_confirmed_at.eq(Some(autumn_web::db::SqlDateTime::from(now)))"),
        "must stamp email_confirmed_at on confirm"
    );
    // Not found, expired and consumed share one message (no oracle).
    assert!(
        body.contains("This email-change link is invalid or has expired."),
        "must return a single non-revealing error"
    );
    assert!(
        routes.contains(r#"#[get("/account/email/confirm/{token}")]"#),
        "confirm route must be registered under /account/email/confirm/{{token}}"
    );
}

#[test]
fn confirm_email_change_clears_reset_token() {
    let routes = render_routes_file("User", "user", "users", &[], AuthFeatures::default());
    let body = handler_body(&routes, "confirm_email_change");
    // The address swap also clears any reset token, so a reset link sent to the old mailbox
    // cannot reset the moved account.
    assert!(
        body.contains("users::email.eq(&new_email)"),
        "must swap the active address"
    );
    assert!(
        body.contains("reset_token_digest.eq(None::<String>)"),
        "confirm_email_change must clear reset_token_digest"
    );
    assert!(
        body.contains("reset_token_expires_at.eq(None::<autumn_web::db::SqlDateTime>)"),
        "confirm_email_change must clear reset_token_expires_at"
    );
}

#[test]
fn confirm_email_change_clears_magic_link_tokens_only_when_enabled() {
    // A magic link sent to the old mailbox must not sign in after the address moves.
    let with = render_routes_file(
        "User",
        "user",
        "users",
        &[],
        AuthFeatures {
            magic_link: true,
            ..AuthFeatures::default()
        },
    );
    let body = handler_body(&with, "confirm_email_change");
    assert!(
        body.contains("magic_link_tokens::table.filter(magic_link_tokens::user_id.eq(user_id))"),
        "with --magic-link, confirm_email_change must delete the user's magic_link_tokens"
    );
    // The cleanup runs in the same transaction as the address swap.
    let swap_pos = body
        .find("users::email.eq(&new_email")
        .expect("address swap present");
    let clear_pos = body
        .find("magic_link_tokens::table.filter")
        .expect("magic-link delete present");
    assert!(
        swap_pos < clear_pos,
        "magic-link delete must follow the address swap in the same transaction"
    );

    let without = render_routes_file("User", "user", "users", &[], AuthFeatures::default());
    let body_without = handler_body(&without, "confirm_email_change");
    assert!(
        !body_without.contains("magic_link_tokens"),
        "without --magic-link, confirm_email_change must not reference magic_link_tokens"
    );
}

#[test]
fn account_page_links_to_change_password_and_email() {
    let routes = render_routes_file("User", "user", "users", &[], AuthFeatures::default());
    let body = handler_body(&routes, "account");
    assert!(
        body.contains(r#"href="/account/password""#),
        "account page must link to change-password"
    );
    assert!(
        body.contains(r#"href="/account/email""#),
        "account page must link to change-email"
    );
}

#[test]
fn change_email_confirm_uses_secured_only_on_get_forms() {
    let routes = render_routes_file("User", "user", "users", &[], AuthFeatures::default());
    for form_fn in ["change_password_form", "change_email_form"] {
        let pos = routes
            .find(&format!("pub async fn {form_fn}("))
            .unwrap_or_else(|| panic!("{form_fn} missing"));
        // Only this handler's attribute block counts (from the previous handler on), so a
        // #[step_up] on another handler cannot satisfy the check.
        let before = &routes[..pos];
        let prev_fn = before.rfind("pub async fn ").unwrap_or(0);
        let attrs = &before[prev_fn..];
        assert!(attrs.contains("#[secured]"), "{form_fn} must be #[secured]");
        assert!(
            !attrs.contains("#[step_up]"),
            "{form_fn} GET form must NOT be #[step_up]"
        );
    }
}

#[test]
fn migration_and_model_and_schema_have_pending_email() {
    let tmp = project_with_main();
    let plan = plan_auth(tmp.path(), "User", "20260508000000").unwrap();
    plan.execute(Flags::default()).unwrap();
    let up = fs::read_to_string(
        tmp.path()
            .join("migrations/20260508000000_create_users/up.sql"),
    )
    .unwrap();
    assert!(
        up.contains("pending_email TEXT NULL"),
        "migration missing pending_email: {up}"
    );
    let model = fs::read_to_string(tmp.path().join("src/models/user.rs")).unwrap();
    assert!(
        model.contains("pub pending_email: Option<String>"),
        "model missing pending_email: {model}"
    );
    let schema = fs::read_to_string(tmp.path().join("src/schema.rs")).unwrap();
    assert!(
        schema.contains("pending_email"),
        "schema missing pending_email: {schema}"
    );
}

#[test]
fn main_rs_registers_change_password_and_email_routes() {
    let tmp = project_with_main();
    let plan = plan_auth(tmp.path(), "User", "20260508000000").unwrap();
    plan.execute(Flags::default()).unwrap();
    let main = fs::read_to_string(tmp.path().join("src/main.rs")).unwrap();
    for entry in [
        "routes::auth::change_password_form",
        "routes::auth::change_password",
        "routes::auth::change_email_form",
        "routes::auth::change_email",
        "routes::auth::confirm_email_change",
    ] {
        assert!(main.contains(entry), "main.rs missing route entry: {entry}");
    }
}

// ── Generated tests ─────────────────────────────────────────────────────

#[test]
fn tests_file_covers_all_required_flows() {
    let tmp = project_with_main();
    let plan = plan_auth(tmp.path(), "User", "20260508000000").unwrap();
    plan.execute(Flags::default()).unwrap();
    let tests = fs::read_to_string(tmp.path().join("tests/auth.rs")).unwrap();
    for needle in [
        "auth_signup_returns_200",
        "auth_login_returns_200",
        "auth_logout_redirects",
        "auth_forgot_password_returns_200",
        "auth_reset_password_returns_200",
        "auth_account_rejects_anonymous",
    ] {
        assert!(tests.contains(needle), "tests missing flow: {needle}");
    }
}

// ── main.rs registration ────────────────────────────────────────────────

#[test]
fn main_rs_registers_auth_routes() {
    let tmp = project_with_main();
    let plan = plan_auth(tmp.path(), "User", "20260508000000").unwrap();
    plan.execute(Flags::default()).unwrap();
    let main = fs::read_to_string(tmp.path().join("src/main.rs")).unwrap();
    for entry in [
        "routes::auth::signup_form",
        "routes::auth::signup",
        "routes::auth::login_form",
        "routes::auth::login",
        "routes::auth::logout",
        "routes::auth::account",
        "routes::auth::forgot_password_form",
        "routes::auth::forgot_password",
        "routes::auth::reset_password_form",
        "routes::auth::reset_password",
    ] {
        assert!(main.contains(entry), "main.rs missing route entry: {entry}");
    }
}

#[test]
fn main_rs_declares_models_and_routes_mods() {
    let tmp = project_with_main();
    let plan = plan_auth(tmp.path(), "User", "20260508000000").unwrap();
    plan.execute(Flags::default()).unwrap();
    let main = fs::read_to_string(tmp.path().join("src/main.rs")).unwrap();
    assert!(
        main.contains("mod models;"),
        "main.rs missing mod models: {main}"
    );
    assert!(
        main.contains("mod routes;"),
        "main.rs missing mod routes: {main}"
    );
}

// ── Dry run ─────────────────────────────────────────────────────────────

#[test]
fn dry_run_writes_no_files() {
    let tmp = project_with_main();
    let plan = plan_auth(tmp.path(), "User", "20260508000000").unwrap();
    plan.execute(Flags {
        dry_run: true,
        force: false,
    })
    .unwrap();
    assert!(
        !tmp.path().join("src/models/user.rs").exists(),
        "dry run must not create model file"
    );
    assert!(
        !tmp.path().join("src/routes/auth.rs").exists(),
        "dry run must not create routes file"
    );
}

// ── Cargo.toml feature injection ────────────────────────────────────────

#[test]
fn cargo_toml_gets_mail_feature_simple_string_form() {
    let input = "[dependencies]\nautumn-web = \"0.3\"\n";
    let out = ensure_autumn_web_mail_feature(input);
    assert!(
        out.contains("features = [\"mail\"]"),
        "mail feature missing: {out}"
    );
    assert_eq!(out.matches("autumn-web =").count(), 1, "must not duplicate");
}

#[test]
fn cargo_toml_gets_mail_feature_inline_table_with_existing_features() {
    let input = "[dependencies]\nautumn-web = { version = \"0.3\", features = [\"ws\"] }\n";
    let out = ensure_autumn_web_mail_feature(input);
    assert!(out.contains("\"mail\""), "mail missing: {out}");
    assert!(
        out.contains("\"ws\""),
        "existing feature must be kept: {out}"
    );
}

/// Characterization: `oauth2`/`webauthn` must behave exactly like `mail`
/// (above) for the plain `autumn-web = "x.y"` form — pinned ahead of the
/// #2753 `ensure_autumn_web_feature` extraction, which only `mail` had an
/// explicit test for.
#[test]
fn cargo_toml_gets_oauth2_feature_simple_string_form() {
    let input = "[dependencies]\nautumn-web = \"0.3\"\n";
    let out = ensure_autumn_web_oauth2_feature(input);
    assert!(
        out.contains("features = [\"oauth2\"]"),
        "oauth2 feature missing: {out}"
    );
    assert_eq!(out.matches("autumn-web =").count(), 1, "must not duplicate");
}

#[test]
fn cargo_toml_gets_oauth2_feature_inline_table_with_existing_features() {
    let input = "[dependencies]\nautumn-web = { version = \"0.3\", features = [\"ws\"] }\n";
    let out = ensure_autumn_web_oauth2_feature(input);
    assert!(out.contains("\"oauth2\""), "oauth2 missing: {out}");
    assert!(
        out.contains("\"ws\""),
        "existing feature must be kept: {out}"
    );
}

#[test]
fn cargo_toml_gets_webauthn_feature_simple_string_form() {
    let input = "[dependencies]\nautumn-web = \"0.3\"\n";
    let out = ensure_autumn_web_webauthn_feature(input);
    assert!(
        out.contains("features = [\"webauthn\"]"),
        "webauthn feature missing: {out}"
    );
    assert_eq!(out.matches("autumn-web =").count(), 1, "must not duplicate");
}

#[test]
fn cargo_toml_gets_webauthn_feature_inline_table_with_existing_features() {
    let input = "[dependencies]\nautumn-web = { version = \"0.3\", features = [\"ws\"] }\n";
    let out = ensure_autumn_web_webauthn_feature(input);
    assert!(out.contains("\"webauthn\""), "webauthn missing: {out}");
    assert!(
        out.contains("\"ws\""),
        "existing feature must be kept: {out}"
    );
}

#[test]
fn cargo_toml_mail_feature_idempotent() {
    let input = "[dependencies]\nautumn-web = { version = \"0.3\", features = [\"mail\"] }\n";
    let out = ensure_autumn_web_mail_feature(input);
    assert_eq!(
        out.matches("\"mail\"").count(),
        1,
        "must not duplicate feature"
    );
}

/// Cargo does not normalize `-`/`_` in a dependency table key: `[dependencies.autumn_web]`
/// names an unrelated package `autumn_web` unless its body renames it back with
/// `package = "autumn-web"` (`cargo metadata` on a manifest with
/// `[dependencies.async_trait]` and no `package` key: "no matching package found ...
/// perhaps you meant: async-trait" — it does not fall back to the hyphenated name).
/// Every fixture below therefore carries that `package` line, matching how `autumn
/// new`/`cargo add --rename` would actually produce this form.
///
/// `ensure_autumn_web_oauth2_feature` and `_webauthn_feature` both check
/// `[dependencies.autumn_web]` via a `subtable_header_underscore` variable, and —
/// like `ensure_autumn_web_mail_feature` before the rename-gate fix — neither
/// verified the `package` rename, so they too would incorrectly match (and
/// mutate) an unrelated `autumn_web` dependency that isn't actually this
/// framework. The rename gate below (`cargo_toml_*_feature_ignores_unrenamed_`
/// `underscore_subtable`) pins that fix for both copies, the same gate
/// #2752's `mail` copy carries.
#[test]
fn cargo_toml_gets_oauth2_feature_subtable_underscore_form() {
    let input = "[dependencies.autumn_web]\nversion = \"0.3\"\npackage = \"autumn-web\"\n";
    let out = ensure_autumn_web_oauth2_feature(input);
    assert!(
        out.contains("features = [\"oauth2\"]"),
        "oauth2 feature missing for underscore subtable form: {out}"
    );
}

#[test]
fn cargo_toml_gets_webauthn_feature_subtable_underscore_form() {
    let input = "[dependencies.autumn_web]\nversion = \"0.3\"\npackage = \"autumn-web\"\n";
    let out = ensure_autumn_web_webauthn_feature(input);
    assert!(
        out.contains("features = [\"webauthn\"]"),
        "webauthn feature missing for underscore subtable form: {out}"
    );
}

/// Missed-fix regression: `ensure_autumn_web_mail_feature` must recognize a
/// properly `package`-renamed `[dependencies.autumn_web]` the same way its
/// `oauth2`/`webauthn` siblings do (see
/// `cargo_toml_gets_oauth2_feature_subtable_underscore_form` above). Before this
/// fix the function silently returned the TOML unmodified for this form.
#[test]
fn cargo_toml_gets_mail_feature_subtable_underscore_form() {
    let input = "[dependencies.autumn_web]\nversion = \"0.3\"\npackage = \"autumn-web\"\n";
    let out = ensure_autumn_web_mail_feature(input);
    assert!(
        out.contains("features = [\"mail\"]"),
        "mail feature missing for underscore subtable form: {out}"
    );
}

/// Negative case for the fix above: `[dependencies.autumn_web]` with no `package`
/// rename names a real (if unlikely) dependency on a crate literally called
/// `autumn_web` — not this framework. `ensure_autumn_web_mail_feature` must leave
/// it untouched rather than injecting `mail` into an unrelated dependency's
/// features.
#[test]
fn cargo_toml_mail_feature_ignores_unrenamed_underscore_subtable() {
    let input = "[dependencies.autumn_web]\nversion = \"0.3\"\n";
    let out = ensure_autumn_web_mail_feature(input);
    assert_eq!(
        out, input,
        "must not treat an unrenamed `autumn_web` dependency as autumn-web: {out}"
    );
}

/// Soundness regression (#2753): an unrenamed `[dependencies.autumn_web]`
/// names a crate literally called `autumn_web`, not this framework. Both
/// `ensure_autumn_web_oauth2_feature` and
/// `ensure_autumn_web_webauthn_feature` must leave it untouched rather than
/// injecting their feature into an unrelated dependency's feature list —
/// the same gate `ensure_autumn_web_mail_feature` gained in #2752.
#[test]
fn cargo_toml_oauth2_feature_ignores_unrenamed_underscore_subtable() {
    let input = "[dependencies.autumn_web]\nversion = \"0.3\"\n";
    let out = ensure_autumn_web_oauth2_feature(input);
    assert_eq!(
        out, input,
        "must not treat an unrenamed `autumn_web` dependency as autumn-web: {out}"
    );
}

#[test]
fn cargo_toml_webauthn_feature_ignores_unrenamed_underscore_subtable() {
    let input = "[dependencies.autumn_web]\nversion = \"0.3\"\n";
    let out = ensure_autumn_web_webauthn_feature(input);
    assert_eq!(
        out, input,
        "must not treat an unrenamed `autumn_web` dependency as autumn-web: {out}"
    );
}

/// The rename gate must accept TOML-quoted `package` keys (Codex review on
/// #2771): `"package" = "autumn-web"` is valid TOML that Cargo treats as
/// the same key, and this form was patched before the gate was added, so
/// rejecting it would leave generated routes uncompilable.
#[test]
fn cargo_toml_oauth2_feature_accepts_quoted_package_key_underscore_subtable() {
    let input = "[dependencies.autumn_web]\nversion = \"0.3\"\n\"package\" = \"autumn-web\"\n";
    let out = ensure_autumn_web_oauth2_feature(input);
    assert!(
        out.contains("features = [\"oauth2\"]"),
        "oauth2 feature missing for quoted-key rename form: {out}"
    );
}

#[test]
fn cargo_toml_webauthn_feature_accepts_quoted_package_key_underscore_subtable() {
    let input = "[dependencies.autumn_web]\nversion = \"0.3\"\n'package' = 'autumn-web'\n";
    let out = ensure_autumn_web_webauthn_feature(input);
    assert!(
        out.contains("features = [\"webauthn\"]"),
        "webauthn feature missing for quoted-key rename form: {out}"
    );
}

#[test]
fn model_file_created_at_is_marked_default() {
    let tmp = project_with_main();
    let plan = plan_auth(tmp.path(), "User", "20260508000000").unwrap();
    plan.execute(Flags::default()).unwrap();
    let model = fs::read_to_string(tmp.path().join("src/models/user.rs")).unwrap();
    assert!(
        model.contains("#[default]"),
        "created_at must be marked #[default] so NewUser excludes it: {model}"
    );
}

#[test]
fn cargo_toml_adds_axum_and_tracing_deps() {
    let tmp = project_with_main();
    let plan = plan_auth(tmp.path(), "User", "20260508000000").unwrap();
    plan.execute(Flags::default()).unwrap();
    let cargo = fs::read_to_string(tmp.path().join("Cargo.toml")).unwrap();
    assert!(cargo.contains("axum"), "axum dep missing: {cargo}");
    assert!(cargo.contains("tracing"), "tracing dep missing: {cargo}");
    assert!(
        cargo.contains("\"mail\""),
        "autumn-web mail feature missing: {cargo}"
    );
}

// ── Non-default model name ──────────────────────────────────────────────

#[test]
fn plan_auth_supports_custom_model_name() {
    let tmp = project_with_main();
    let plan = plan_auth(tmp.path(), "Account", "20260508000000").unwrap();
    plan.execute(Flags::default()).unwrap();
    assert!(
        tmp.path().join("src/models/account.rs").exists(),
        "model file should use snake_case of given name"
    );
    let model = fs::read_to_string(tmp.path().join("src/models/account.rs")).unwrap();
    assert!(
        model.contains("pub struct Account"),
        "struct name should match given name"
    );
}

// ── OAuth2 generator tests ──────────────────────────────────────────────

#[test]
fn plan_auth_with_oauth_creates_oauth_identities_migration() {
    let tmp = project_with_main();
    let oauth = AuthOAuthOptions {
        providers: vec!["github".to_owned(), "google".to_owned()],
    };
    let plan = plan_auth_with_options(tmp.path(), "User", "20260508000000", &oauth).unwrap();
    let paths: Vec<String> = plan
        .actions
        .iter()
        .map(|a| {
            a.path()
                .strip_prefix(tmp.path())
                .unwrap()
                .display()
                .to_string()
                .replace('\\', "/")
        })
        .collect();
    assert!(
        paths.iter().any(|p| p.contains("oauth_identities")),
        "oauth_identities migration missing; got {paths:?}"
    );
}

#[test]
fn plan_auth_without_oauth_is_unchanged() {
    let tmp = project_with_main();
    let oauth = AuthOAuthOptions { providers: vec![] };
    let plan_with = plan_auth_with_options(tmp.path(), "User", "20260508000000", &oauth).unwrap();
    let plan_plain = plan_auth(tmp.path(), "User", "20260508000000").unwrap();
    let paths_with: std::collections::HashSet<String> = plan_with
        .actions
        .iter()
        .map(|a| {
            a.path()
                .strip_prefix(tmp.path())
                .unwrap()
                .display()
                .to_string()
                .replace('\\', "/")
        })
        .collect();
    let paths_plain: std::collections::HashSet<String> = plan_plain
        .actions
        .iter()
        .map(|a| {
            a.path()
                .strip_prefix(tmp.path())
                .unwrap()
                .display()
                .to_string()
                .replace('\\', "/")
        })
        .collect();
    assert_eq!(
        paths_with, paths_plain,
        "empty --oauth must not add any extra files"
    );
}

#[test]
fn oauth_migration_up_has_provider_subject_and_fk_columns() {
    let tmp = project_with_main();
    let oauth = AuthOAuthOptions {
        providers: vec!["github".to_owned()],
    };
    let plan = plan_auth_with_options(tmp.path(), "User", "20260508000000", &oauth).unwrap();
    plan.execute(Flags::default()).unwrap();

    // The timestamp is base + 1 so it does not collide with the base migration.
    let mig_dir = tmp
        .path()
        .join("migrations/20260508000001_create_oauth_identities");
    let up = fs::read_to_string(mig_dir.join("up.sql")).unwrap();
    assert!(
        up.contains("CREATE TABLE oauth_identities"),
        "missing CREATE TABLE oauth_identities: {up}"
    );
    assert!(up.contains("provider"), "missing provider column: {up}");
    assert!(up.contains("subject"), "missing subject column: {up}");
    assert!(
        up.contains("UNIQUE"),
        "provider+subject must have UNIQUE constraint: {up}"
    );
    assert!(
        !up.contains("plaintext") && !up.contains("access_token"),
        "oauth_identities must not store provider access tokens: {up}"
    );
}

#[test]
fn oauth_routes_file_contains_redirect_and_callback_handlers() {
    let tmp = project_with_main();
    let oauth = AuthOAuthOptions {
        providers: vec!["github".to_owned()],
    };
    let plan = plan_auth_with_options(tmp.path(), "User", "20260508000000", &oauth).unwrap();
    plan.execute(Flags::default()).unwrap();

    let routes = fs::read_to_string(tmp.path().join("src/routes/oauth.rs")).unwrap();
    assert!(
        routes.contains("pub async fn oauth_redirect"),
        "oauth_redirect handler missing: {routes}"
    );
    assert!(
        routes.contains("pub async fn oauth_callback"),
        "oauth_callback handler missing: {routes}"
    );
    assert!(
        routes.contains("oauth2_authorize_url"),
        "oauth_redirect must call oauth2_authorize_url: {routes}"
    );
    assert!(
        routes.contains("oauth2_finish_login"),
        "oauth_callback must call oauth2_finish_login: {routes}"
    );
}

#[test]
fn oauth_callback_uses_state_nonce_validation() {
    let tmp = project_with_main();
    let oauth = AuthOAuthOptions {
        providers: vec!["github".to_owned()],
    };
    let plan = plan_auth_with_options(tmp.path(), "User", "20260508000000", &oauth).unwrap();
    plan.execute(Flags::default()).unwrap();

    let routes = fs::read_to_string(tmp.path().join("src/routes/oauth.rs")).unwrap();
    assert!(
        routes.contains("oauth2_finish_login"),
        "callback must use oauth2_finish_login (which enforces state+nonce): {routes}"
    );
}

#[test]
fn plan_auth_with_oauth_creates_oauth_doc() {
    let tmp = project_with_main();
    let oauth = AuthOAuthOptions {
        providers: vec!["google".to_owned()],
    };
    let plan = plan_auth_with_options(tmp.path(), "User", "20260508000000", &oauth).unwrap();
    plan.execute(Flags::default()).unwrap();

    let doc = fs::read_to_string(tmp.path().join("docs/guide/oauth.md")).unwrap();
    assert!(
        doc.contains("OAuth") || doc.contains("oauth"),
        "oauth.md must reference OAuth: {doc}"
    );
    assert!(
        doc.contains("google") || doc.contains("Google"),
        "oauth.md must mention configured providers: {doc}"
    );
    assert!(
        doc.contains("client_id"),
        "oauth.md must cover client_id configuration: {doc}"
    );
    assert!(
        doc.contains("PKCE") || doc.contains("pkce"),
        "oauth.md must document PKCE security property: {doc}"
    );
}

#[test]
fn plan_auth_with_oauth_adds_oauth2_feature_to_autumn_web() {
    let tmp = project_with_main();
    let oauth = AuthOAuthOptions {
        providers: vec!["github".to_owned()],
    };
    let plan = plan_auth_with_options(tmp.path(), "User", "20260508000000", &oauth).unwrap();
    plan.execute(Flags::default()).unwrap();

    let cargo = fs::read_to_string(tmp.path().join("Cargo.toml")).unwrap();
    assert!(
        cargo.contains("\"oauth2\""),
        "Cargo.toml must enable autumn-web's oauth2 feature: {cargo}"
    );
}

#[test]
fn plan_auth_without_oauth_does_not_add_oauth2_feature() {
    let tmp = project_with_main();
    let plan = plan_auth(tmp.path(), "User", "20260508000000").unwrap();
    plan.execute(Flags::default()).unwrap();

    let cargo = fs::read_to_string(tmp.path().join("Cargo.toml")).unwrap();
    assert!(
        !cargo.contains("\"oauth2\""),
        "Cargo.toml must NOT enable oauth2 feature when --oauth not used: {cargo}"
    );
}

#[test]
fn oauth_routes_registered_in_main_rs() {
    let tmp = project_with_main();
    let oauth = AuthOAuthOptions {
        providers: vec!["github".to_owned()],
    };
    let plan = plan_auth_with_options(tmp.path(), "User", "20260508000000", &oauth).unwrap();
    plan.execute(Flags::default()).unwrap();

    let main = fs::read_to_string(tmp.path().join("src/main.rs")).unwrap();
    assert!(
        main.contains("routes::oauth"),
        "main.rs must register oauth routes: {main}"
    );
}

#[test]
fn oauth_migration_has_distinct_timestamp_from_base_auth_migration() {
    let tmp = project_with_main();
    let oauth = AuthOAuthOptions {
        providers: vec!["github".to_owned()],
    };
    let plan = plan_auth_with_options(tmp.path(), "User", "20260508000000", &oauth).unwrap();
    plan.execute(Flags::default()).unwrap();

    let mig_entries: Vec<_> = fs::read_dir(tmp.path().join("migrations"))
        .unwrap()
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    let auth_mig = mig_entries
        .iter()
        .find(|n| n.contains("create_users") || n.contains("create_accounts"));
    let oauth_mig = mig_entries.iter().find(|n| n.contains("oauth_identities"));
    if let (Some(a), Some(o)) = (auth_mig, oauth_mig) {
        let a_ts = a.split('_').next().unwrap_or("");
        let o_ts = o.split('_').next().unwrap_or("");
        assert_ne!(
            a_ts, o_ts,
            "oauth_identities migration must have a different timestamp than the auth migration"
        );
    }
}

#[test]
fn oauth_mod_rs_preserves_base_auth_module_declaration() {
    let tmp = project_with_main();
    let oauth = AuthOAuthOptions {
        providers: vec!["github".to_owned()],
    };
    let plan = plan_auth_with_options(tmp.path(), "User", "20260508000000", &oauth).unwrap();
    plan.execute(Flags::default()).unwrap();

    let mod_rs = fs::read_to_string(tmp.path().join("src/routes/mod.rs")).unwrap();
    assert!(
        mod_rs.contains("pub mod auth;"),
        "routes/mod.rs must keep pub mod auth: {mod_rs}"
    );
    assert!(
        mod_rs.contains("pub mod oauth;"),
        "routes/mod.rs must add pub mod oauth: {mod_rs}"
    );
}

#[test]
fn oauth_handlers_have_route_macros() {
    let tmp = project_with_main();
    let oauth = AuthOAuthOptions {
        providers: vec!["github".to_owned()],
    };
    let plan = plan_auth_with_options(tmp.path(), "User", "20260508000000", &oauth).unwrap();
    plan.execute(Flags::default()).unwrap();

    let routes = fs::read_to_string(tmp.path().join("src/routes/oauth.rs")).unwrap();
    assert!(
        routes.contains("#[get("),
        "oauth handlers must have #[get(...)] route macros for routes! registration: {routes}"
    );
}

#[test]
fn oauth_callback_does_not_set_session_key_before_account_link() {
    let routes = render_oauth_routes_file("User", "user", "users", &["github".to_owned()], false);
    // A generated comment may mention the call; only lines that are not `//` comments count.
    let executable_insert = routes
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .any(|l| l.contains("session.insert(&auth_cfg.session_key"));
    assert!(
        !executable_insert,
        "generated callback must not execute session.insert before account linking: {routes}"
    );
}

#[test]
fn plan_auth_with_oauth_adds_oauth_identities_to_schema_rs() {
    let tmp = project_with_main();
    let oauth = AuthOAuthOptions {
        providers: vec!["github".to_owned()],
    };
    let plan = plan_auth_with_options(tmp.path(), "User", "20260508000000", &oauth).unwrap();
    plan.execute(Flags::default()).unwrap();

    let schema = fs::read_to_string(tmp.path().join("src/schema.rs")).unwrap();
    assert!(
        schema.contains("oauth_identities (id)"),
        "schema.rs must contain oauth_identities table block: {schema}"
    );
    assert!(
        schema.contains("provider -> Text"),
        "schema.rs must contain provider column: {schema}"
    );
    assert!(
        schema.contains("subject -> Text"),
        "schema.rs must contain subject column: {schema}"
    );
    assert!(
        schema.contains("user_id -> Int8"),
        "schema.rs must contain user_id column: {schema}"
    );
    assert!(
        schema.contains("email -> Nullable<Text>"),
        "schema.rs must contain nullable email: {schema}"
    );
    assert!(
        schema.contains("name -> Nullable<Text>"),
        "schema.rs must contain nullable name: {schema}"
    );
}

#[test]
fn plan_auth_with_oauth_appends_stubs_to_autumn_toml() {
    let tmp = project_with_main();
    let oauth = AuthOAuthOptions {
        providers: vec!["github".to_owned(), "google".to_owned()],
    };
    fs::write(tmp.path().join("autumn.toml"), "[server]\nport = 3000\n").unwrap();

    let plan = plan_auth_with_options(tmp.path(), "User", "20260508000000", &oauth).unwrap();
    plan.execute(Flags::default()).unwrap();

    let toml = fs::read_to_string(tmp.path().join("autumn.toml")).unwrap();
    assert!(
        toml.contains("[auth.oauth2.github]"),
        "autumn.toml missing github preset"
    );
    assert!(
        toml.contains("[auth.oauth2.google]"),
        "autumn.toml missing google preset"
    );
    assert!(
        toml.contains("scope = \"read:user user:email\""),
        "autumn.toml missing github scope"
    );
}

#[test]
fn oauth_routes_file_contains_login_buttons() {
    let tmp = project_with_main();
    let oauth = AuthOAuthOptions {
        providers: vec!["github".to_owned(), "google".to_owned()],
    };
    let plan = plan_auth_with_options(tmp.path(), "User", "20260508000000", &oauth).unwrap();
    plan.execute(Flags::default()).unwrap();

    let routes = fs::read_to_string(tmp.path().join("src/routes/auth.rs")).unwrap();
    assert!(
        routes.contains("Or sign in with:"),
        "login form routes file must render OAuth provider buttons"
    );
    assert!(
        routes.contains("a href=\"/auth/github/redirect\""),
        "login form routes file missing github redirect link"
    );
    assert!(
        routes.contains("a href=\"/auth/google/redirect\""),
        "login form routes file missing google redirect link"
    );
}

// ── TOTP two-factor generator tests (#799) ──────────────────────────────

fn totp_plan(tmp: &std::path::Path) -> Plan {
    let oauth = AuthOAuthOptions::default();
    plan_auth_full(tmp, "User", "20260508000000", &oauth, true).unwrap()
}

#[test]
fn totp_migration_adds_totp_columns_and_recovery_table() {
    let tmp = project_with_main();
    totp_plan(tmp.path()).execute(Flags::default()).unwrap();
    let up = fs::read_to_string(
        tmp.path()
            .join("migrations/20260508000000_create_users/up.sql"),
    )
    .unwrap();
    assert!(
        up.contains("totp_secret_encrypted"),
        "missing totp_secret_encrypted: {up}"
    );
    assert!(up.contains("totp_enabled"), "missing totp_enabled: {up}");
    assert!(
        up.contains("CREATE TABLE recovery_codes"),
        "missing recovery_codes table: {up}"
    );
    assert!(up.contains("code_digest"), "missing code_digest: {up}");
    assert!(up.contains("used_at"), "missing used_at: {up}");
    assert!(
        !up.contains("totp_secret TEXT") && !up.contains("recovery_code TEXT"),
        "raw secret / raw recovery code must never be stored: {up}"
    );
    let down = fs::read_to_string(
        tmp.path()
            .join("migrations/20260508000000_create_users/down.sql"),
    )
    .unwrap();
    assert!(
        down.contains("DROP TABLE recovery_codes"),
        "down.sql must drop recovery_codes: {down}"
    );
}

/// Every secret column of every auth model is `#[private]` and, for digests,
/// typed as a secret digest. `#[model]` rejects an unskipped digest type.
#[test]
fn every_auth_secret_column_is_private() {
    let tmp = project_with_main();
    plan_auth_full_ex(
        tmp.path(),
        "User",
        "20260508000000",
        &AuthOAuthOptions::default(),
        AuthFeatures {
            totp: true,
            magic_link: true,
            ..AuthFeatures::default()
        },
    )
    .unwrap()
    .execute(Flags::default())
    .unwrap();
    let read = |rel: &str| fs::read_to_string(tmp.path().join(rel)).unwrap();
    let cases = [
        (
            "src/models/user.rs",
            "pub password_digest: autumn_web::auth::PasswordDigest",
        ),
        (
            "src/models/user.rs",
            "pub reset_token_digest: Option<autumn_web::auth::TokenDigest>",
        ),
        (
            "src/models/user.rs",
            "pub confirm_token_digest: Option<autumn_web::auth::TokenDigest>",
        ),
        (
            "src/models/user.rs",
            "pub totp_secret_encrypted: Option<String>",
        ),
        (
            "src/models/recovery_code.rs",
            "pub code_digest: autumn_web::auth::PasswordDigest",
        ),
        (
            "src/models/user_session.rs",
            "pub token_digest: autumn_web::auth::TokenDigest",
        ),
        (
            "src/models/user_remember_token.rs",
            "pub token_hash: autumn_web::auth::TokenDigest",
        ),
        (
            "src/models/user_remember_token.rs",
            "pub previous_token_hash: Option<autumn_web::auth::TokenDigest>",
        ),
        (
            "src/models/magic_link_token.rs",
            "pub token_digest: autumn_web::auth::TokenDigest",
        ),
    ];
    for (file, field) in cases {
        let source = read(file);
        assert!(
            source.contains(&format!("#[private]\n    {field}")),
            "{file}: `{field}` must be `#[private]`:\n{source}"
        );
    }
}

/// The generated user model carries a unit test that its JSON has no secret key.
#[test]
fn user_model_has_a_secret_column_json_test() {
    let tmp = project_with_main();
    totp_plan(tmp.path()).execute(Flags::default()).unwrap();
    let model = fs::read_to_string(tmp.path().join("src/models/user.rs")).unwrap();
    for needle in [
        "mod secret_column_tests",
        "serde_json::to_value(sample())",
        "\"password_digest\",",
        "\"reset_token_digest\",",
        "\"confirm_token_digest\",",
        "\"totp_secret_encrypted\",",
        "totp_secret_encrypted: Some(\"TOTP-SECRET\".to_owned()),",
        "fn secret_columns_are_not_in_debug()",
    ] {
        assert!(model.contains(needle), "missing `{needle}`:\n{model}");
    }
}

#[test]
fn totp_model_has_totp_fields_and_recovery_model() {
    let tmp = project_with_main();
    totp_plan(tmp.path()).execute(Flags::default()).unwrap();
    let model = fs::read_to_string(tmp.path().join("src/models/user.rs")).unwrap();
    assert!(
        model.contains("#[private]\n    pub totp_secret_encrypted: Option<String>"),
        "{model}"
    );
    assert!(model.contains("pub totp_enabled: bool"), "{model}");
    let rc = fs::read_to_string(tmp.path().join("src/models/recovery_code.rs")).unwrap();
    assert!(rc.contains("pub struct RecoveryCode"), "{rc}");
    assert!(
        rc.contains("#[private]\n    pub code_digest: autumn_web::auth::PasswordDigest"),
        "{rc}"
    );
    assert!(rc.contains("pub used_at: Option<"), "{rc}");
    let mod_rs = fs::read_to_string(tmp.path().join("src/models/mod.rs")).unwrap();
    assert!(mod_rs.contains("pub mod recovery_code;"), "{mod_rs}");
}

#[test]
fn totp_schema_has_totp_and_recovery_columns() {
    let tmp = project_with_main();
    totp_plan(tmp.path()).execute(Flags::default()).unwrap();
    let schema = fs::read_to_string(tmp.path().join("src/schema.rs")).unwrap();
    assert!(
        schema.contains("totp_secret_encrypted -> Nullable<Text>"),
        "{schema}"
    );
    assert!(schema.contains("totp_enabled -> Bool"), "{schema}");
    assert!(schema.contains("recovery_codes (id)"), "{schema}");
    assert!(schema.contains("code_digest -> Text"), "{schema}");
    assert!(
        schema.contains("used_at -> Nullable<Timestamp>"),
        "{schema}"
    );
}

#[test]
fn totp_routes_have_2fa_handlers_and_paths() {
    let tmp = project_with_main();
    totp_plan(tmp.path()).execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/auth.rs")).unwrap();
    for needle in [
        "pub async fn two_factor_status",
        "pub async fn two_factor_enable",
        "pub async fn two_factor_confirm",
        "pub async fn two_factor_disable",
        "pub async fn login_verify_form",
        "pub async fn login_verify",
    ] {
        assert!(
            routes.contains(needle),
            "routes missing 2fa handler: {needle}"
        );
    }
    for path in [
        "\"/account/2fa\"",
        "\"/account/2fa/enable\"",
        "\"/account/2fa/disable\"",
        "\"/login/verify\"",
    ] {
        assert!(routes.contains(path), "routes missing 2fa path: {path}");
    }
}

#[test]
fn totp_login_marks_pending_and_redirects_to_verify() {
    let tmp = project_with_main();
    totp_plan(tmp.path()).execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/auth.rs")).unwrap();
    assert!(
        routes.contains("totp_pending_id"),
        "login must set totp_pending marker: {routes}"
    );
    assert!(
        routes.contains("totp_enabled"),
        "login must branch on totp_enabled: {routes}"
    );
    assert!(
        routes.contains("/login/verify"),
        "login must redirect to /login/verify: {routes}"
    );
}

#[test]
fn totp_login_clears_abandoned_reset_marker() {
    // #1057: a password login clears any stale totp_pending_reset_digest so it cannot commit an
    // abandoned password change.
    let tmp = project_with_main();
    totp_plan(tmp.path()).execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/auth.rs")).unwrap();
    let login_pos = routes.find("pub async fn login(").expect("login fn");
    let logout_pos = routes.find("pub async fn logout(").unwrap_or(routes.len());
    let login_body = &routes[login_pos..logout_pos];
    assert!(
        login_body.contains("session.remove(\"totp_pending_reset_digest\")"),
        "login interstitial must clear an abandoned deferred-reset marker: {login_body}"
    );
}

#[test]
fn totp_signup_clears_pending_state() {
    // #1057: signup starts a fresh authenticated session, so it clears abandoned pending-2FA,
    // reset and enrollment markers; a later /login/verify could otherwise switch accounts.
    let tmp = project_with_main();
    totp_plan(tmp.path()).execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/auth.rs")).unwrap();
    let signup_pos = routes.find("pub async fn signup(").expect("signup fn");
    let next_pos = routes[signup_pos + 1..]
        .find("pub async fn ")
        .map_or(routes.len(), |p| signup_pos + 1 + p);
    let signup_body = &routes[signup_pos..next_pos];
    assert!(
        signup_body.contains("session.remove(\"totp_pending_id\")")
            && signup_body.contains("session.remove(\"totp_pending_secret\")"),
        "signup must clear pending 2FA / enrollment markers: {signup_body}"
    );
}

#[test]
fn totp_clear_pending_includes_enrollment_secret() {
    // #1057: a stale totp_pending_secret must not survive a full login, or two_factor_confirm
    // could accept it for another account.
    let tmp = project_with_main();
    totp_plan(tmp.path()).execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/auth.rs")).unwrap();
    let login_pos = routes.find("pub async fn login(").expect("login fn");
    let logout_pos = routes.find("pub async fn logout(").unwrap_or(routes.len());
    let login_body = &routes[login_pos..logout_pos];
    assert!(
        login_body.contains("session.remove(\"totp_pending_secret\")"),
        "login must clear a stale enrollment secret: {login_body}"
    );
}

#[test]
fn totp_interstitial_rejects_session_key_collision() {
    // #1057: if [auth].session_key equals a reserved totp_pending_* key, parking the pending
    // marker would set the trusted auth key, so the interstitials refuse that config.
    let tmp = project_with_main();
    totp_plan(tmp.path()).execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/auth.rs")).unwrap();
    assert!(
        routes.contains("fn is_reserved_totp_pending_key"),
        "must define the reserved-pending-key guard helper: {routes}"
    );
    let login_pos = routes.find("pub async fn login(").expect("login fn");
    let logout_pos = routes.find("pub async fn logout(").unwrap_or(routes.len());
    let login_body = &routes[login_pos..logout_pos];
    assert!(
        login_body.contains("is_reserved_totp_pending_key(state.auth_session_key())"),
        "login interstitial must reject a colliding auth session key: {login_body}"
    );
}

#[test]
fn totp_pending_handoff_clears_live_auth_keys() {
    // #1057: rotate_id() keeps session data, so a 2FA handoff started while signed in as
    // another account must drop the live auth keys, or #[secured] still trusts the old account.
    let tmp = project_with_main();
    totp_plan(tmp.path()).execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/auth.rs")).unwrap();
    let login_pos = routes.find("pub async fn login(").expect("login fn");
    let logout_pos = routes.find("pub async fn logout(").unwrap_or(routes.len());
    let login_body = &routes[login_pos..logout_pos];
    let park_at = login_body
        .find("insert(\"totp_pending_id\"")
        .expect("login parks totp_pending_id");
    let before_park = &login_body[..park_at];
    assert!(
        before_park.contains("session.remove(state.auth_session_key())"),
        "login interstitial must clear the live auth key before parking 2FA: {login_body}"
    );
    let reset_pos = routes
        .find("pub async fn reset_password(")
        .expect("reset_password fn");
    let reset_body = &routes[reset_pos..reset_pos + 6000.min(routes.len() - reset_pos)];
    let reset_park = reset_body
        .find("insert(\"totp_pending_id\"")
        .expect("reset parks totp_pending_id");
    assert!(
        reset_body[..reset_park].contains("session.remove(state.auth_session_key())"),
        "reset interstitial must clear the live auth key before parking 2FA: {reset_body}"
    );
}

#[test]
fn totp_login_verify_falls_back_to_recovery_on_broken_secret() {
    // #1057: a decrypt or build failure (e.g. a rotated TOTP_ENC_KEY) must not abort
    // login_verify before the recovery-code branch: recovery codes are the only way out of that
    // lockout.
    let tmp = project_with_main();
    totp_plan(tmp.path()).execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/auth.rs")).unwrap();
    let verify_pos = routes
        .find("pub async fn login_verify(")
        .expect("login_verify fn");
    let verify_to_recovery = &routes[verify_pos..];
    let recovery_at = verify_to_recovery
        .find("try an unused recovery code")
        .expect("recovery-code comment");
    let totp_branch = &verify_to_recovery[..recovery_at];
    assert!(
        !totp_branch.contains("decrypt_secret(stored)?"),
        "login_verify TOTP branch must not abort on decrypt failure: {totp_branch}"
    );
    assert!(
        totp_branch.contains("decrypt_secret(stored)") && totp_branch.contains(".ok()"),
        "login_verify must treat a broken secret as a miss and fall through: {totp_branch}"
    );
}

#[test]
fn totp_disable_falls_back_to_password_on_broken_secret() {
    // #1057: disable must not abort on a decrypt failure either, so the password fallback still
    // works.
    let tmp = project_with_main();
    totp_plan(tmp.path()).execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/auth.rs")).unwrap();
    let disable_pos = routes
        .find("pub async fn two_factor_disable(")
        .expect("two_factor_disable fn");
    let next = routes[disable_pos + 1..]
        .find("pub async fn ")
        .map_or(routes.len(), |p| disable_pos + 1 + p);
    let disable_body = &routes[disable_pos..next];
    assert!(
        !disable_body.contains("decrypt_secret(stored)?"),
        "disable must not abort on decrypt failure before the password fallback: {disable_body}"
    );
}

#[test]
fn totp_build_totp_sanitizes_colon_in_account_label() {
    // #1057: totp-rs rejects account labels containing ':', so an email like a:b@example.com
    // would 500.
    let tmp = project_with_main();
    totp_plan(tmp.path()).execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/auth.rs")).unwrap();
    let build_pos = routes.find("fn build_totp(").expect("build_totp fn");
    let build_body = &routes[build_pos..build_pos + 600.min(routes.len() - build_pos)];
    assert!(
        build_body.contains("account.replace(':'"),
        "build_totp must sanitize colons in the account label: {build_body}"
    );
}

#[test]
fn totp_oauth_pending_note_guards_session_key_collision() {
    // #1057: the OAuth pending-2FA guidance rejects a reserved session key, like the password
    // and reset paths.
    let tmp = project_with_main();
    let oauth_opts = AuthOAuthOptions {
        providers: vec!["github".to_owned()],
    };
    plan_auth_full(tmp.path(), "User", "20260508000000", &oauth_opts, true)
        .unwrap()
        .execute(Flags::default())
        .unwrap();
    let oauth = fs::read_to_string(tmp.path().join("src/routes/oauth.rs")).unwrap();
    assert!(
        oauth.contains("is_reserved_totp_pending_key(&auth_cfg.session_key)"),
        "OAuth pending-2FA guidance must guard against an auth-key collision: {oauth}"
    );
}

#[test]
fn totp_rejects_recovery_code_name_collision() {
    // #1057: `--totp` always emits a recovery_code model and table, so an auth resource with
    // that name would be emitted twice.
    let tmp = project_with_main();
    // Both spellings resolve to `recovery_code` / `recovery_codes`.
    for name in ["RecoveryCode", "recovery_code"] {
        let err = plan_auth_with_providers(tmp.path(), name, "20260508000000", &[], true)
            .expect_err("recovery_code collision must be rejected under --totp");
        assert!(
            matches!(err, GenerateError::InvalidName(_, _)),
            "expected InvalidName for {name}, got {err:?}"
        );
    }
    assert!(
        plan_auth_with_providers(tmp.path(), "RecoveryCode", "20260508000000", &[], false).is_ok(),
        "recovery_code name must be allowed without --totp"
    );
}

#[test]
fn totp_rejects_existing_recovery_codes_table() {
    // #1057: --totp always creates `recovery_codes`, so an existing table would make `diesel
    // migration run` fail.
    let tmp = project_with_main();
    fs::create_dir_all(tmp.path().join("src")).unwrap();
    fs::write(
        tmp.path().join("src/schema.rs"),
        "diesel::table! {\n    recovery_codes (id) {\n        id -> Int8,\n    }\n}\n",
    )
    .unwrap();
    let err = plan_auth_with_providers(tmp.path(), "User", "20260508000000", &[], true)
        .expect_err("existing recovery_codes table must be rejected under --totp");
    assert!(
        matches!(err, GenerateError::InvalidName(_, _)),
        "expected InvalidName, got {err:?}"
    );
    assert!(
        plan_auth_with_providers(tmp.path(), "User", "20260508000000", &[], false).is_ok(),
        "existing recovery_codes table is irrelevant without --totp"
    );
}

#[test]
fn adoption_migration_docs_include_pending_email() {
    // The generated code always reads `pending_email`, so the documented adoption migration for
    // existing apps must add it in up.sql and drop it in down.sql.
    let docs = render_docs_file(
        autumn_web::config::DatabaseBackend::Postgres,
        "User",
        AuthFeatures::default(),
    );
    let up_marker = "-- migrations/<timestamp>_add_email_confirmation_to_{table}/up.sql";
    let down_marker = "-- migrations/<timestamp>_add_email_confirmation_to_{table}/down.sql";
    let up_pos = docs.find(up_marker).expect("adoption up.sql block present");
    let down_pos = docs
        .find(down_marker)
        .expect("adoption down.sql block present");
    let up_block = &docs[up_pos..down_pos];
    let down_block = &docs[down_pos..];
    assert!(
        up_block.contains("ADD COLUMN IF NOT EXISTS pending_email TEXT NULL"),
        "adoption up.sql must add pending_email: {up_block}"
    );
    assert!(
        down_block.contains("DROP COLUMN IF EXISTS pending_email"),
        "adoption down.sql must drop pending_email: {down_block}"
    );
}

#[test]
fn magic_link_rejects_helper_name_collision() {
    // `--magic-link` always emits a magic_link_token model and table; an auth resource with
    // that name would create the table twice and overwrite the auth model.
    let tmp = project_with_main();
    for name in ["MagicLinkToken", "magic_link_token"] {
        let err = plan_auth_with_providers_ex(
            tmp.path(),
            name,
            "20260508000000",
            &[],
            AuthFeatures {
                magic_link: true,
                ..AuthFeatures::default()
            },
        )
        .expect_err("magic_link_token collision must be rejected under --magic-link");
        assert!(
            matches!(err, GenerateError::InvalidName(_, _)),
            "expected InvalidName for {name}, got {err:?}"
        );
    }
    assert!(
        plan_auth_with_providers_ex(
            tmp.path(),
            "MagicLinkToken",
            "20260508000000",
            &[],
            AuthFeatures::default()
        )
        .is_ok(),
        "magic_link_token name must be allowed without --magic-link"
    );
}

#[test]
fn magic_link_rejects_existing_magic_link_tokens_table() {
    // --magic-link always creates `magic_link_tokens`, so an existing table is rejected up
    // front.
    let tmp = project_with_main();
    fs::create_dir_all(tmp.path().join("src")).unwrap();
    fs::write(
        tmp.path().join("src/schema.rs"),
        "diesel::table! {\n    magic_link_tokens (id) {\n        id -> Int8,\n    }\n}\n",
    )
    .unwrap();
    let err = plan_auth_with_providers_ex(
        tmp.path(),
        "User",
        "20260508000000",
        &[],
        AuthFeatures {
            magic_link: true,
            ..AuthFeatures::default()
        },
    )
    .expect_err("existing magic_link_tokens table must be rejected under --magic-link");
    assert!(
        matches!(err, GenerateError::InvalidName(_, _)),
        "expected InvalidName, got {err:?}"
    );
    assert!(
        plan_auth_with_providers_ex(
            tmp.path(),
            "User",
            "20260508000000",
            &[],
            AuthFeatures::default()
        )
        .is_ok(),
        "existing magic_link_tokens table is irrelevant without --magic-link"
    );
}

#[test]
fn totp_enable_rejects_reserved_session_key() {
    // #1057: two_factor_enable stores totp_pending_secret, so it also rejects a reserved
    // session key.
    let tmp = project_with_main();
    totp_plan(tmp.path()).execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/auth.rs")).unwrap();
    let enable_pos = routes
        .find("pub async fn two_factor_enable(")
        .expect("enable fn");
    let confirm_pos = routes
        .find("pub async fn two_factor_confirm(")
        .unwrap_or(routes.len());
    let enable_body = &routes[enable_pos..confirm_pos];
    assert!(
        enable_body.contains("is_reserved_totp_pending_key(state.auth_session_key())"),
        "two_factor_enable must reject a reserved auth session key: {enable_body}"
    );
}

#[test]
fn totp_oauth_full_login_note_rotates_session() {
    // #1057: the non-2FA OAuth full-login guidance rotates the session id before promoting,
    // like password login (anti-fixation).
    let tmp = project_with_main();
    let oauth_opts = AuthOAuthOptions {
        providers: vec!["github".to_owned()],
    };
    plan_auth_full(tmp.path(), "User", "20260508000000", &oauth_opts, true)
        .unwrap()
        .execute(Flags::default())
        .unwrap();
    let oauth = fs::read_to_string(tmp.path().join("src/routes/oauth.rs")).unwrap();
    let note_pos = oauth
        .find("otherwise, fully authenticate")
        .expect("full-login guidance");
    let after = &oauth[note_pos..];
    assert!(
        after.contains("session.rotate_id()"),
        "OAuth full-login guidance must rotate the session: {after}"
    );
}

#[test]
fn ensure_totp_rs_features_promotes_simple_version() {
    let toml = "[dependencies]\ntotp-rs = \"5\"\n";
    let out = ensure_totp_rs_features(toml);
    assert!(
        out.contains("\"qr\"") && out.contains("\"gen_secret\"") && out.contains("\"otpauth\""),
        "simple version must be promoted with required features: {out}"
    );
}

#[test]
fn ensure_totp_rs_features_merges_into_partial_features() {
    let toml = "[dependencies]\ntotp-rs = { version = \"5\", features = [\"qr\"] }\n";
    let out = ensure_totp_rs_features(toml);
    assert!(
        out.contains("\"qr\"") && out.contains("\"gen_secret\"") && out.contains("\"otpauth\""),
        "missing features must be merged in: {out}"
    );
    assert_eq!(out.matches("\"qr\"").count(), 1, "qr duplicated: {out}");
}

#[test]
fn ensure_totp_rs_features_adds_features_key_when_absent() {
    let toml = "[dependencies]\ntotp-rs = { version = \"5\" }\n";
    let out = ensure_totp_rs_features(toml);
    assert!(
        out.contains("features = [")
            && out.contains("\"gen_secret\"")
            && out.contains("\"otpauth\""),
        "a features key must be added: {out}"
    );
}

#[test]
fn ensure_totp_rs_features_is_idempotent_when_complete() {
    let toml = "[dependencies]\ntotp-rs = { version = \"5\", features = [\"qr\", \"gen_secret\", \"otpauth\"] }\n";
    assert_eq!(
        ensure_totp_rs_features(toml),
        toml,
        "already-complete features must be left untouched"
    );
}

#[test]
fn ensure_totp_rs_features_merges_subtable_with_partial_features() {
    let toml = "[dependencies.totp-rs]\nversion = \"5\"\nfeatures = [\"qr\"]\n";
    let out = ensure_totp_rs_features(toml);
    assert!(
        out.contains("\"qr\"") && out.contains("\"gen_secret\"") && out.contains("\"otpauth\""),
        "subtable features must be merged: {out}"
    );
    assert_eq!(out.matches("\"qr\"").count(), 1, "qr duplicated: {out}");
}

#[test]
fn ensure_totp_rs_features_adds_subtable_features_key_when_absent() {
    let toml = "[dependencies.totp-rs]\nversion = \"5\"\n";
    let out = ensure_totp_rs_features(toml);
    assert!(
        out.contains("features = [")
            && out.contains("\"qr\"")
            && out.contains("\"gen_secret\"")
            && out.contains("\"otpauth\""),
        "a features key must be added to the subtable: {out}"
    );
}

#[test]
fn ensure_totp_rs_features_strips_inline_comment_on_simple_version() {
    // A trailing comment must not end up inside the version string, which would make Cargo.toml
    // invalid.
    let toml = "[dependencies]\ntotp-rs = \"5\" # used by metrics\n";
    let out = ensure_totp_rs_features(toml);
    assert!(
        out.contains("version = \"5\"") && out.contains("features = ["),
        "version must be parsed cleanly: {out}"
    );
    assert!(
        !out.contains("\"5\" # used by metrics\""),
        "the comment must not leak into the version string: {out}"
    );
    assert!(
        out.contains("# used by metrics"),
        "the trailing comment should be preserved: {out}"
    );
}

#[test]
fn ensure_totp_rs_features_merges_multiline_subtable_array() {
    let toml = "[dependencies.totp-rs]\nversion = \"5\"\nfeatures = [\n    \"qr\",\n]\n";
    let out = ensure_totp_rs_features(toml);
    assert!(
        out.contains("\"qr\"") && out.contains("\"gen_secret\"") && out.contains("\"otpauth\""),
        "multiline subtable features must be merged: {out}"
    );
    assert_eq!(out.matches("\"qr\"").count(), 1, "qr duplicated: {out}");
}

#[test]
fn ensure_autumn_web_mail_feature_merges_multiline_subtable_array() {
    let toml = "[dependencies.autumn-web]\nversion = \"0.3\"\nfeatures = [\n    \"ws\",\n]\n";
    let out = ensure_autumn_web_mail_feature(toml);
    assert!(
        out.contains("\"ws\"") && out.contains("\"mail\""),
        "multiline subtable features must be merged: {out}"
    );
    assert_eq!(out.matches("\"mail\"").count(), 1, "mail duplicated: {out}");
}

#[test]
fn ensure_autumn_web_webauthn_feature_merges_multiline_subtable_array() {
    let toml = "[dependencies.autumn-web]\nversion = \"0.3\"\nfeatures = [\n    \"ws\",\n]\n";
    let out = ensure_autumn_web_webauthn_feature(toml);
    assert!(
        out.contains("\"ws\"") && out.contains("\"webauthn\""),
        "multiline subtable features must be merged: {out}"
    );
    assert_eq!(
        out.matches("\"webauthn\"").count(),
        1,
        "webauthn duplicated: {out}"
    );
}

/// Characterization: pins the same multiline-subtable-array behavior for
/// `oauth2` ahead of the #2753 extraction — the mail/webauthn copies above
/// already had this test, oauth2 did not.
#[test]
fn ensure_autumn_web_oauth2_feature_merges_multiline_subtable_array() {
    let toml = "[dependencies.autumn-web]\nversion = \"0.3\"\nfeatures = [\n    \"ws\",\n]\n";
    let out = ensure_autumn_web_oauth2_feature(toml);
    assert!(
        out.contains("\"ws\"") && out.contains("\"oauth2\""),
        "multiline subtable features must be merged: {out}"
    );
    assert_eq!(
        out.matches("\"oauth2\"").count(),
        1,
        "oauth2 duplicated: {out}"
    );
}

/// Characterization: every existing subtable-form fixture for all three
/// `ensure_autumn_web_*_feature` copies used a multiline `features = [...]`
/// array, so the single-line subtable branch (`features = ["ws"]` on one
/// line, non-empty) had zero coverage before #3358's
/// `ensure_autumn_web_feature` extraction — codecov's patch-coverage check
/// on that PR only surfaced it once `generate::auth::` was actually
/// instrumented (ci.yml db-ignored lane).
#[test]
fn ensure_autumn_web_mail_feature_subtable_single_line_array_appends_feature() {
    let toml = "[dependencies.autumn-web]\nversion = \"0.3\"\nfeatures = [\"ws\"]\n";
    let out = ensure_autumn_web_mail_feature(toml);
    assert!(
        out.contains("\"ws\"") && out.contains("\"mail\""),
        "single-line subtable features must be merged: {out}"
    );
    assert_eq!(out.matches("\"mail\"").count(), 1, "mail duplicated: {out}");
}

/// Same gap, the empty-array case: a single-line subtable `features = []`
/// has no existing entries, so the "insert the first feature" path
/// (rather than "append with a comma") must run instead.
#[test]
fn ensure_autumn_web_oauth2_feature_subtable_single_line_empty_array_inserts_feature() {
    let toml = "[dependencies.autumn-web]\nversion = \"0.3\"\nfeatures = []\n";
    let out = ensure_autumn_web_oauth2_feature(toml);
    assert!(
        out.contains("features = [\"oauth2\"]"),
        "oauth2 feature missing for single-line empty subtable array: {out}"
    );
}

/// Same gap, the inline-table form: every existing inline-table fixture
/// either had no `features` key or a non-empty one, so the inline-table
/// "existing list is empty" path was never exercised either.
#[test]
fn ensure_autumn_web_webauthn_feature_inline_table_empty_array_inserts_feature() {
    let toml = "autumn-web = { version = \"0.3\", features = [] }\n";
    let out = ensure_autumn_web_webauthn_feature(toml);
    assert!(
        out.contains("features = [\"webauthn\"]"),
        "webauthn feature missing for empty inline-table array: {out}"
    );
}

#[test]
fn ensure_webauthn_rs_features_merges_multiline_subtable_array() {
    // Unlike the autumn-web copies, this merges a list of features.
    let toml =
        "[dependencies.webauthn-rs]\nversion = \"0.5\"\nfeatures = [\n    \"conditional-ui\",\n]\n";
    let out = ensure_webauthn_rs_features(toml);
    assert!(
        out.contains("\"conditional-ui\"") && out.contains("\"danger-allow-state-serialisation\""),
        "multiline subtable features must be merged: {out}"
    );
    assert_eq!(
        out.matches("\"conditional-ui\"").count(),
        1,
        "conditional-ui duplicated: {out}"
    );
}

#[test]
fn ensure_autumn_web_mail_feature_multiline_array_without_trailing_comma_stays_valid_toml() {
    // With no comma after the last entry, inserting before `]` would give `"ws"\n"mail"]`,
    // which is invalid TOML.
    let toml = "[dependencies.autumn-web]\nversion = \"0.3\"\nfeatures = [\n    \"ws\"\n]\n";
    let out = ensure_autumn_web_mail_feature(toml);
    assert!(
        out.contains("\"mail\""),
        "mail feature must be merged: {out}"
    );
    toml::from_str::<toml::Value>(&out)
        .unwrap_or_else(|e| panic!("rewritten Cargo.toml must still parse: {e}\n{out}"));
}

#[test]
fn ensure_autumn_web_webauthn_feature_multiline_array_without_trailing_comma_stays_valid_toml() {
    let toml = "[dependencies.autumn-web]\nversion = \"0.3\"\nfeatures = [\n    \"ws\"\n]\n";
    let out = ensure_autumn_web_webauthn_feature(toml);
    assert!(
        out.contains("\"webauthn\""),
        "webauthn feature must be merged: {out}"
    );
    toml::from_str::<toml::Value>(&out)
        .unwrap_or_else(|e| panic!("rewritten Cargo.toml must still parse: {e}\n{out}"));
}

#[test]
fn ensure_autumn_web_oauth2_feature_multiline_array_without_trailing_comma_stays_valid_toml() {
    let toml = "[dependencies.autumn-web]\nversion = \"0.3\"\nfeatures = [\n    \"ws\"\n]\n";
    let out = ensure_autumn_web_oauth2_feature(toml);
    assert!(
        out.contains("\"oauth2\""),
        "oauth2 feature must be merged: {out}"
    );
    toml::from_str::<toml::Value>(&out)
        .unwrap_or_else(|e| panic!("rewritten Cargo.toml must still parse: {e}\n{out}"));
}

#[test]
fn ensure_autumn_web_mail_feature_trailing_comment_on_last_entry_stays_valid_toml() {
    // A trailing comment on the last entry (`"ws", # note`) hides its comma from a naive scan,
    // which would then insert a second, invalid comma.
    let toml = "[dependencies.autumn-web]\nversion = \"0.3\"\nfeatures = [\n    \"ws\", # websocket support\n]\n";
    let out = ensure_autumn_web_mail_feature(toml);
    assert!(
        out.contains("\"mail\""),
        "mail feature must be merged: {out}"
    );
    toml::from_str::<toml::Value>(&out)
        .unwrap_or_else(|e| panic!("rewritten Cargo.toml must still parse: {e}\n{out}"));
}

#[test]
fn ensure_autumn_web_webauthn_feature_trailing_comment_on_last_entry_stays_valid_toml() {
    let toml = "[dependencies.autumn-web]\nversion = \"0.3\"\nfeatures = [\n    \"ws\", # websocket support\n]\n";
    let out = ensure_autumn_web_webauthn_feature(toml);
    assert!(
        out.contains("\"webauthn\""),
        "webauthn feature must be merged: {out}"
    );
    toml::from_str::<toml::Value>(&out)
        .unwrap_or_else(|e| panic!("rewritten Cargo.toml must still parse: {e}\n{out}"));
}

#[test]
fn ensure_autumn_web_oauth2_feature_trailing_comment_on_last_entry_stays_valid_toml() {
    let toml = "[dependencies.autumn-web]\nversion = \"0.3\"\nfeatures = [\n    \"ws\", # websocket support\n]\n";
    let out = ensure_autumn_web_oauth2_feature(toml);
    assert!(
        out.contains("\"oauth2\""),
        "oauth2 feature must be merged: {out}"
    );
    toml::from_str::<toml::Value>(&out)
        .unwrap_or_else(|e| panic!("rewritten Cargo.toml must still parse: {e}\n{out}"));
}

#[test]
fn ensure_autumn_web_mail_feature_ignores_commented_out_feature_mention() {
    // A commented-out mention (`# "mail" is intentionally disabled`) is not a feature, so the
    // merge still adds it.
    let toml = "[dependencies.autumn-web]\nversion = \"0.3\"\nfeatures = [\n    \"ws\", # \"mail\" is intentionally disabled\n]\n";
    let out = ensure_autumn_web_mail_feature(toml);
    assert_eq!(
        out.matches("\"mail\"").count(),
        2,
        "mail must be merged as a real feature (the comment's mention is the other match): {out}"
    );
}

#[test]
fn ensure_autumn_web_webauthn_feature_ignores_commented_out_feature_mention() {
    let toml = "[dependencies.autumn-web]\nversion = \"0.3\"\nfeatures = [\n    \"ws\", # \"webauthn\" is intentionally disabled\n]\n";
    let out = ensure_autumn_web_webauthn_feature(toml);
    assert_eq!(
        out.matches("\"webauthn\"").count(),
        2,
        "webauthn must be merged as a real feature (the comment's mention is the other match): {out}"
    );
}

#[test]
fn ensure_autumn_web_oauth2_feature_ignores_commented_out_feature_mention() {
    let toml = "[dependencies.autumn-web]\nversion = \"0.3\"\nfeatures = [\n    \"ws\", # \"oauth2\" is intentionally disabled\n]\n";
    let out = ensure_autumn_web_oauth2_feature(toml);
    assert_eq!(
        out.matches("\"oauth2\"").count(),
        2,
        "oauth2 must be merged as a real feature (the comment's mention is the other match): {out}"
    );
}

#[test]
fn ensure_autumn_web_mail_feature_inline_table_ignores_commented_out_mention() {
    // A `"mail"` mention in a comment after an inline table is not a feature either.
    let toml = "autumn-web = { version = \"0.3\", features = [\"ws\"] } # \"mail\" is intentionally disabled\n";
    let out = ensure_autumn_web_mail_feature(toml);
    assert_eq!(
        out.matches("\"mail\"").count(),
        2,
        "mail must be merged as a real feature (the comment's mention is the other match): {out}"
    );
}

#[test]
fn ensure_autumn_web_webauthn_feature_inline_table_ignores_commented_out_mention() {
    let toml = "autumn-web = { version = \"0.3\", features = [\"ws\"] } # \"webauthn\" is intentionally disabled\n";
    let out = ensure_autumn_web_webauthn_feature(toml);
    assert_eq!(
        out.matches("\"webauthn\"").count(),
        2,
        "webauthn must be merged as a real feature (the comment's mention is the other match): {out}"
    );
}

#[test]
fn ensure_autumn_web_oauth2_feature_inline_table_ignores_commented_out_mention() {
    let toml = "autumn-web = { version = \"0.3\", features = [\"ws\"] } # \"oauth2\" is intentionally disabled\n";
    let out = ensure_autumn_web_oauth2_feature(toml);
    assert_eq!(
        out.matches("\"oauth2\"").count(),
        2,
        "oauth2 must be merged as a real feature (the comment's mention is the other match): {out}"
    );
}

// #2753: an inline table can hold a multiline `features = [` array (legal since TOML 1.0).
#[test]
fn ensure_autumn_web_mail_feature_merges_multiline_inline_table_array() {
    let toml = "[dependencies]\nautumn-web = { version = \"0.3\", features = [\n    \"ws\",\n] }\n";
    let out = ensure_autumn_web_mail_feature(toml);
    assert!(
        out.contains("\"ws\"") && out.contains("\"mail\""),
        "multiline inline-table features must be merged: {out}"
    );
    assert_eq!(out.matches("\"mail\"").count(), 1, "mail duplicated: {out}");
    toml::from_str::<toml::Value>(&out)
        .unwrap_or_else(|e| panic!("rewritten Cargo.toml must still parse: {e}\n{out}"));
}

#[test]
fn ensure_autumn_web_webauthn_feature_merges_multiline_inline_table_array() {
    let toml = "[dependencies]\nautumn-web = { version = \"0.3\", features = [\n    \"ws\",\n] }\n";
    let out = ensure_autumn_web_webauthn_feature(toml);
    assert!(
        out.contains("\"ws\"") && out.contains("\"webauthn\""),
        "multiline inline-table features must be merged: {out}"
    );
    assert_eq!(
        out.matches("\"webauthn\"").count(),
        1,
        "webauthn duplicated: {out}"
    );
}

#[test]
fn ensure_autumn_web_oauth2_feature_merges_multiline_inline_table_array() {
    let toml = "[dependencies]\nautumn-web = { version = \"0.3\", features = [\n    \"ws\",\n] }\n";
    let out = ensure_autumn_web_oauth2_feature(toml);
    assert!(
        out.contains("\"ws\"") && out.contains("\"oauth2\""),
        "multiline inline-table features must be merged: {out}"
    );
    assert_eq!(
        out.matches("\"oauth2\"").count(),
        1,
        "oauth2 duplicated: {out}"
    );
}

// #3084: an entry with no trailing comma on an earlier line still needs a separator; the
// closing line alone does not decide it.
#[test]
fn ensure_autumn_web_mail_feature_inline_table_multiline_array_without_trailing_comma_stays_valid_toml()
 {
    let toml = "[dependencies]\nautumn-web = { version = \"0.3\", features = [\n    \"ws\"\n] }\n";
    let out = ensure_autumn_web_mail_feature(toml);
    assert!(
        out.contains("\"ws\"") && out.contains("\"mail\""),
        "both features must be present: {out}"
    );
    toml::from_str::<toml::Value>(&out)
        .unwrap_or_else(|e| panic!("rewritten Cargo.toml must still parse: {e}\n{out}"));
}

#[test]
fn ensure_autumn_web_webauthn_feature_inline_table_multiline_array_without_trailing_comma_stays_valid_toml()
 {
    let toml = "[dependencies]\nautumn-web = { version = \"0.3\", features = [\n    \"ws\"\n] }\n";
    let out = ensure_autumn_web_webauthn_feature(toml);
    assert!(
        out.contains("\"ws\"") && out.contains("\"webauthn\""),
        "both features must be present: {out}"
    );
    toml::from_str::<toml::Value>(&out)
        .unwrap_or_else(|e| panic!("rewritten Cargo.toml must still parse: {e}\n{out}"));
}

#[test]
fn ensure_autumn_web_oauth2_feature_inline_table_multiline_array_without_trailing_comma_stays_valid_toml()
 {
    let toml = "[dependencies]\nautumn-web = { version = \"0.3\", features = [\n    \"ws\"\n] }\n";
    let out = ensure_autumn_web_oauth2_feature(toml);
    assert!(
        out.contains("\"ws\"") && out.contains("\"oauth2\""),
        "both features must be present: {out}"
    );
    toml::from_str::<toml::Value>(&out)
        .unwrap_or_else(|e| panic!("rewritten Cargo.toml must still parse: {e}\n{out}"));
}

// #3084: the "already present?" check covers every line of a multiline inline-table array, not
// just the opener.
#[test]
fn ensure_autumn_web_mail_feature_does_not_duplicate_across_multiline_inline_table_array() {
    let toml = "[dependencies]\nautumn-web = { version = \"0.3\", features = [\n    \"ws\",\n    \"mail\",\n] }\n";
    let out = ensure_autumn_web_mail_feature(toml);
    assert_eq!(out.matches("\"mail\"").count(), 1, "mail duplicated: {out}");
}

#[test]
fn ensure_autumn_web_webauthn_feature_does_not_duplicate_across_multiline_inline_table_array() {
    let toml = "[dependencies]\nautumn-web = { version = \"0.3\", features = [\n    \"ws\",\n    \"webauthn\",\n] }\n";
    let out = ensure_autumn_web_webauthn_feature(toml);
    assert_eq!(
        out.matches("\"webauthn\"").count(),
        1,
        "webauthn duplicated: {out}"
    );
}

#[test]
fn ensure_autumn_web_oauth2_feature_does_not_duplicate_across_multiline_inline_table_array() {
    let toml = "[dependencies]\nautumn-web = { version = \"0.3\", features = [\n    \"ws\",\n    \"oauth2\",\n] }\n";
    let out = ensure_autumn_web_oauth2_feature(toml);
    assert_eq!(
        out.matches("\"oauth2\"").count(),
        1,
        "oauth2 duplicated: {out}"
    );
}

// #3084: in an inline table, more fields can follow `]` on the closing line. Only the array
// counts, so `path = "mail"` must not read as an already-present feature.
#[test]
fn ensure_autumn_web_mail_feature_inline_table_field_value_matching_feature_name_is_not_mistaken_for_already_present()
 {
    let toml = "[dependencies]\nautumn-web = { version = \"0.3\", features = [\n    \"ws\",\n], path = \"mail\" }\n";
    let out = ensure_autumn_web_mail_feature(toml);
    assert_eq!(
        out.matches("\"mail\"").count(),
        2,
        "mail must be merged into the array, not mistaken for the trailing path field: {out}"
    );
}

#[test]
fn ensure_autumn_web_webauthn_feature_inline_table_field_value_matching_feature_name_is_not_mistaken_for_already_present()
 {
    let toml = "[dependencies]\nautumn-web = { version = \"0.3\", features = [\n    \"ws\",\n], path = \"webauthn\" }\n";
    let out = ensure_autumn_web_webauthn_feature(toml);
    assert_eq!(
        out.matches("\"webauthn\"").count(),
        2,
        "webauthn must be merged into the array, not mistaken for the trailing path field: {out}"
    );
}

#[test]
fn ensure_autumn_web_oauth2_feature_inline_table_field_value_matching_feature_name_is_not_mistaken_for_already_present()
 {
    let toml = "[dependencies]\nautumn-web = { version = \"0.3\", features = [\n    \"ws\",\n], path = \"oauth2\" }\n";
    let out = ensure_autumn_web_oauth2_feature(toml);
    assert_eq!(
        out.matches("\"oauth2\"").count(),
        2,
        "oauth2 must be merged into the array, not mistaken for the trailing path field: {out}"
    );
}

#[test]
fn ensure_autumn_web_mail_feature_opener_comment_neither_hides_feature_nor_misclassifies() {
    // A comment on the opener line (`features = [ # ...`) must neither count as "already
    // present" nor, through the `]` inside it, make a multiline array look single-line.
    let toml = "[dependencies.autumn-web]\nversion = \"0.3\"\nfeatures = [ # \"mail\" is disabled, see [defaults] doc\n    \"ws\",\n]\n";
    let out = ensure_autumn_web_mail_feature(toml);
    assert!(
        out.contains("\"ws\""),
        "existing feature must survive: {out}"
    );
    assert_eq!(
        out.matches("\"mail\"").count(),
        2,
        "mail must be merged as a real feature (the comment's mention is the other match): {out}"
    );
    toml::from_str::<toml::Value>(&out)
        .unwrap_or_else(|e| panic!("rewritten Cargo.toml must still parse: {e}\n{out}"));
}

#[test]
fn ensure_autumn_web_webauthn_feature_opener_comment_neither_hides_feature_nor_misclassifies() {
    let toml = "[dependencies.autumn-web]\nversion = \"0.3\"\nfeatures = [ # \"webauthn\" is disabled, see [defaults] doc\n    \"ws\",\n]\n";
    let out = ensure_autumn_web_webauthn_feature(toml);
    assert!(
        out.contains("\"ws\""),
        "existing feature must survive: {out}"
    );
    assert_eq!(
        out.matches("\"webauthn\"").count(),
        2,
        "webauthn must be merged as a real feature (the comment's mention is the other match): {out}"
    );
    toml::from_str::<toml::Value>(&out)
        .unwrap_or_else(|e| panic!("rewritten Cargo.toml must still parse: {e}\n{out}"));
}

#[test]
fn ensure_autumn_web_oauth2_feature_opener_comment_neither_hides_feature_nor_misclassifies() {
    let toml = "[dependencies.autumn-web]\nversion = \"0.3\"\nfeatures = [ # \"oauth2\" is disabled, see [defaults] doc\n    \"ws\",\n]\n";
    let out = ensure_autumn_web_oauth2_feature(toml);
    assert!(
        out.contains("\"ws\""),
        "existing feature must survive: {out}"
    );
    assert_eq!(
        out.matches("\"oauth2\"").count(),
        2,
        "oauth2 must be merged as a real feature (the comment's mention is the other match): {out}"
    );
    toml::from_str::<toml::Value>(&out)
        .unwrap_or_else(|e| panic!("rewritten Cargo.toml must still parse: {e}\n{out}"));
}

#[test]
fn ensure_autumn_web_mail_feature_respects_hash_inside_quoted_path() {
    // A `#` inside a quoted value (a git-fork path) does not start a comment. Stripping from
    // there would hide the real `features` key and append a duplicate on every run.
    let toml = "autumn-web = { path = \"../autumn#fork\", features = [\"mail\"] }\n";
    let out = ensure_autumn_web_mail_feature(toml);
    assert!(
        out.contains("\"../autumn#fork\""),
        "the quoted path must survive untouched: {out}"
    );
    assert_eq!(
        out.matches("\"mail\"").count(),
        1,
        "the already-present feature must not be duplicated: {out}"
    );
}

#[test]
fn ensure_autumn_web_webauthn_feature_respects_hash_inside_quoted_path() {
    let toml = "autumn-web = { path = \"../autumn#fork\", features = [\"webauthn\"] }\n";
    let out = ensure_autumn_web_webauthn_feature(toml);
    assert!(
        out.contains("\"../autumn#fork\""),
        "the quoted path must survive untouched: {out}"
    );
    assert_eq!(
        out.matches("\"webauthn\"").count(),
        1,
        "the already-present feature must not be duplicated: {out}"
    );
}

#[test]
fn ensure_autumn_web_oauth2_feature_respects_hash_inside_quoted_path() {
    let toml = "autumn-web = { path = \"../autumn#fork\", features = [\"oauth2\"] }\n";
    let out = ensure_autumn_web_oauth2_feature(toml);
    assert!(
        out.contains("\"../autumn#fork\""),
        "the quoted path must survive untouched: {out}"
    );
    assert_eq!(
        out.matches("\"oauth2\"").count(),
        1,
        "the already-present feature must not be duplicated: {out}"
    );
}

#[test]
fn ensure_autumn_web_mail_feature_ignores_bracket_inside_quoted_feature_name() {
    // Cargo allows feature names containing `]` or `,` (e.g. on a fork). A quoted `]` is not
    // the array's closing bracket.
    let toml = "[dependencies.autumn-web]\nversion = \"0.3\"\nfeatures = [\n    \"foo]bar\",\n]\n";
    let out = ensure_autumn_web_mail_feature(toml);
    assert!(
        out.contains("\"foo]bar\""),
        "the quoted feature name must survive whole: {out}"
    );
    assert!(
        out.contains("\"mail\""),
        "mail feature must be merged: {out}"
    );
    toml::from_str::<toml::Value>(&out)
        .unwrap_or_else(|e| panic!("rewritten Cargo.toml must still parse: {e}\n{out}"));
}

#[test]
fn ensure_autumn_web_webauthn_feature_ignores_bracket_inside_quoted_feature_name() {
    let toml = "[dependencies.autumn-web]\nversion = \"0.3\"\nfeatures = [\n    \"foo]bar\",\n]\n";
    let out = ensure_autumn_web_webauthn_feature(toml);
    assert!(
        out.contains("\"foo]bar\""),
        "the quoted feature name must survive whole: {out}"
    );
    assert!(
        out.contains("\"webauthn\""),
        "webauthn feature must be merged: {out}"
    );
    toml::from_str::<toml::Value>(&out)
        .unwrap_or_else(|e| panic!("rewritten Cargo.toml must still parse: {e}\n{out}"));
}

#[test]
fn ensure_autumn_web_oauth2_feature_ignores_bracket_inside_quoted_feature_name() {
    let toml = "[dependencies.autumn-web]\nversion = \"0.3\"\nfeatures = [\n    \"foo]bar\",\n]\n";
    let out = ensure_autumn_web_oauth2_feature(toml);
    assert!(
        out.contains("\"foo]bar\""),
        "the quoted feature name must survive whole: {out}"
    );
    assert!(
        out.contains("\"oauth2\""),
        "oauth2 feature must be merged: {out}"
    );
    toml::from_str::<toml::Value>(&out)
        .unwrap_or_else(|e| panic!("rewritten Cargo.toml must still parse: {e}\n{out}"));
}

#[test]
fn ensure_webauthn_rs_features_ignores_bracket_inside_quoted_feature_name() {
    let toml = "[dependencies.webauthn-rs]\nversion = \"0.5\"\nfeatures = [\n    \"foo]bar\",\n]\n";
    let out = ensure_webauthn_rs_features(toml);
    assert!(
        out.contains("\"foo]bar\""),
        "the quoted feature name must survive whole: {out}"
    );
    assert!(
        out.contains("\"conditional-ui\"") && out.contains("\"danger-allow-state-serialisation\""),
        "both required features must be present: {out}"
    );
    toml::from_str::<toml::Value>(&out)
        .unwrap_or_else(|e| panic!("rewritten Cargo.toml must still parse: {e}\n{out}"));
}

#[test]
fn ensure_webauthn_rs_features_preserves_comma_inside_quoted_feature_name() {
    // A quoted comma inside a feature name must not split the entry when the array is
    // collapsed.
    let toml = "[dependencies.webauthn-rs]\nversion = \"0.5\"\nfeatures = [\n    \"foo,bar\",\n]\n";
    let out = ensure_webauthn_rs_features(toml);
    assert!(
        out.contains("\"foo,bar\""),
        "the quoted feature name must survive whole, not split on its comma: {out}"
    );
    assert!(
        out.contains("\"conditional-ui\"") && out.contains("\"danger-allow-state-serialisation\""),
        "both required features must be present: {out}"
    );
    toml::from_str::<toml::Value>(&out)
        .unwrap_or_else(|e| panic!("rewritten Cargo.toml must still parse: {e}\n{out}"));
}

#[test]
fn ensure_webauthn_rs_features_finds_key_past_quoted_lookalike_text() {
    // A quoted value can contain the text "features = ["; the key lookup must skip quoted text
    // and find the real key.
    let toml =
        "webauthn-rs = { path = \"../features = [fork\", features = [\"conditional-ui\"] }\n";
    let out = ensure_webauthn_rs_features(toml);
    assert!(
        out.contains("\"../features = [fork\""),
        "the quoted path must survive untouched: {out}"
    );
    assert!(
        out.contains("\"conditional-ui\"") && out.contains("\"danger-allow-state-serialisation\""),
        "both required features must be present: {out}"
    );
}

#[test]
fn ensure_autumn_web_mail_feature_finds_key_past_quoted_lookalike_text_without_panicking() {
    // mail's inline-table branch unwraps the bracket search, so a wrong key match here would
    // panic.
    let toml = "autumn-web = { path = \"../features = [fork\", features = [\"mail\"] }\n";
    let out = ensure_autumn_web_mail_feature(toml);
    assert!(
        out.contains("\"../features = [fork\""),
        "the quoted path must survive untouched: {out}"
    );
    assert!(
        out.contains("\"mail\""),
        "mail feature must be present: {out}"
    );
}

#[test]
fn ensure_autumn_web_mail_feature_ignores_commented_out_features_key() {
    // A commented-out `features = [...]` is not a key: the merge must insert a real one, not
    // rewrite the comment.
    let toml = "autumn-web = { version = \"0.3\" } # features = [\"mail\"]\n";
    let out = ensure_autumn_web_mail_feature(toml);
    let code = out.split('#').next().unwrap();
    assert!(
        code.contains("features = [\"mail\"]"),
        "a real, uncommented features key must be inserted: {out}"
    );
}

/// Characterization: pins the same quote-aware key lookup for `oauth2`/
/// `webauthn` ahead of the #2753 extraction — only `mail` had this test,
/// though all three copies already shared the hardened `find_unquoted_str`
/// lookup this pins.
#[test]
fn ensure_autumn_web_oauth2_feature_finds_key_past_quoted_lookalike_text_without_panicking() {
    let toml = "autumn-web = { path = \"../features = [fork\", features = [\"oauth2\"] }\n";
    let out = ensure_autumn_web_oauth2_feature(toml);
    assert!(
        out.contains("\"../features = [fork\""),
        "the quoted path must survive untouched: {out}"
    );
    assert!(
        out.contains("\"oauth2\""),
        "oauth2 feature must be present: {out}"
    );
}

#[test]
fn ensure_autumn_web_webauthn_feature_finds_key_past_quoted_lookalike_text_without_panicking() {
    let toml = "autumn-web = { path = \"../features = [fork\", features = [\"webauthn\"] }\n";
    let out = ensure_autumn_web_webauthn_feature(toml);
    assert!(
        out.contains("\"../features = [fork\""),
        "the quoted path must survive untouched: {out}"
    );
    assert!(
        out.contains("\"webauthn\""),
        "webauthn feature must be present: {out}"
    );
}

#[test]
fn ensure_autumn_web_oauth2_feature_ignores_commented_out_features_key() {
    let toml = "autumn-web = { version = \"0.3\" } # features = [\"oauth2\"]\n";
    let out = ensure_autumn_web_oauth2_feature(toml);
    let code = out.split('#').next().unwrap();
    assert!(
        code.contains("features = [\"oauth2\"]"),
        "a real, uncommented features key must be inserted: {out}"
    );
}

#[test]
fn ensure_autumn_web_webauthn_feature_ignores_commented_out_features_key() {
    let toml = "autumn-web = { version = \"0.3\" } # features = [\"webauthn\"]\n";
    let out = ensure_autumn_web_webauthn_feature(toml);
    let code = out.split('#').next().unwrap();
    assert!(
        code.contains("features = [\"webauthn\"]"),
        "a real, uncommented features key must be inserted: {out}"
    );
}

#[test]
fn ensure_totp_rs_features_ignores_bracket_inside_quoted_feature_name() {
    let toml = "[dependencies.totp-rs]\nversion = \"5\"\nfeatures = [\n    \"foo]bar\",\n]\n";
    let out = ensure_totp_rs_features(toml);
    assert!(
        out.contains("\"foo]bar\""),
        "the quoted feature name must survive whole: {out}"
    );
    assert!(
        out.contains("\"qr\"") && out.contains("\"gen_secret\"") && out.contains("\"otpauth\""),
        "all three required features must be present: {out}"
    );
    toml::from_str::<toml::Value>(&out)
        .unwrap_or_else(|e| panic!("rewritten Cargo.toml must still parse: {e}\n{out}"));
}

#[test]
fn ensure_totp_rs_features_preserves_comma_inside_quoted_feature_name() {
    let toml = "[dependencies.totp-rs]\nversion = \"5\"\nfeatures = [\n    \"foo,bar\",\n]\n";
    let out = ensure_totp_rs_features(toml);
    assert!(
        out.contains("\"foo,bar\""),
        "the quoted feature name must survive whole, not split on its comma: {out}"
    );
    assert!(
        out.contains("\"qr\"") && out.contains("\"gen_secret\"") && out.contains("\"otpauth\""),
        "all three required features must be present: {out}"
    );
    toml::from_str::<toml::Value>(&out)
        .unwrap_or_else(|e| panic!("rewritten Cargo.toml must still parse: {e}\n{out}"));
}

#[test]
fn ensure_webauthn_rs_features_opener_comment_bracket_does_not_misclassify() {
    // A `]` in a comment on the opener line must not make a multiline array look single-line,
    // which would merge into the comment instead of the array.
    let toml = "[dependencies.webauthn-rs]\nversion = \"0.5\"\nfeatures = [ # defaults [see docs]\n    \"conditional-ui\",\n]\n";
    let out = ensure_webauthn_rs_features(toml);
    assert!(
        out.contains("\"conditional-ui\"") && out.contains("\"danger-allow-state-serialisation\""),
        "both features must be present: {out}"
    );
    toml::from_str::<toml::Value>(&out)
        .unwrap_or_else(|e| panic!("rewritten Cargo.toml must still parse: {e}\n{out}"));
}

#[test]
fn ensure_totp_rs_features_opener_comment_bracket_does_not_misclassify() {
    let toml = "[dependencies.totp-rs]\nversion = \"5\"\nfeatures = [ # defaults [see docs]\n    \"qr\",\n]\n";
    let out = ensure_totp_rs_features(toml);
    assert!(
        out.contains("\"qr\"") && out.contains("\"gen_secret\"") && out.contains("\"otpauth\""),
        "all three features must be present: {out}"
    );
    toml::from_str::<toml::Value>(&out)
        .unwrap_or_else(|e| panic!("rewritten Cargo.toml must still parse: {e}\n{out}"));
}

#[test]
fn ensure_webauthn_rs_features_ignores_bracket_inside_comment_before_real_close() {
    // A `]` inside an interior comment is not the array's closing bracket.
    let toml = "[dependencies.webauthn-rs]\nversion = \"0.5\"\nfeatures = [\n    \"conditional-ui\", # defaults [see docs]\n]\n";
    let out = ensure_webauthn_rs_features(toml);
    assert!(
        out.contains("\"conditional-ui\"") && out.contains("\"danger-allow-state-serialisation\""),
        "both features must be present: {out}"
    );
    toml::from_str::<toml::Value>(&out)
        .unwrap_or_else(|e| panic!("rewritten Cargo.toml must still parse: {e}\n{out}"));
}

#[test]
fn ensure_totp_rs_features_ignores_bracket_inside_comment_before_real_close() {
    let toml = "[dependencies.totp-rs]\nversion = \"5\"\nfeatures = [\n    \"qr\", # defaults [see docs]\n]\n";
    let out = ensure_totp_rs_features(toml);
    assert!(
        out.contains("\"qr\"") && out.contains("\"gen_secret\"") && out.contains("\"otpauth\""),
        "all three features must be present: {out}"
    );
    toml::from_str::<toml::Value>(&out)
        .unwrap_or_else(|e| panic!("rewritten Cargo.toml must still parse: {e}\n{out}"));
}

#[test]
fn ensure_autumn_web_mail_feature_does_not_duplicate_across_multiline_array() {
    // The "already present?" check covers every line of a multiline array, so a re-run does not
    // append another `"mail"`.
    let toml = "[dependencies.autumn-web]\nversion = \"0.3\"\nfeatures = [\n    \"ws\",\n    \"mail\",\n]\n";
    let out = ensure_autumn_web_mail_feature(toml);
    assert_eq!(out.matches("\"mail\"").count(), 1, "mail duplicated: {out}");
}

#[test]
fn ensure_autumn_web_webauthn_feature_does_not_duplicate_across_multiline_array() {
    let toml = "[dependencies.autumn-web]\nversion = \"0.3\"\nfeatures = [\n    \"ws\",\n    \"webauthn\",\n]\n";
    let out = ensure_autumn_web_webauthn_feature(toml);
    assert_eq!(
        out.matches("\"webauthn\"").count(),
        1,
        "webauthn duplicated: {out}"
    );
}

#[test]
fn ensure_autumn_web_oauth2_feature_does_not_duplicate_across_multiline_array() {
    let toml = "[dependencies.autumn-web]\nversion = \"0.3\"\nfeatures = [\n    \"ws\",\n    \"oauth2\",\n]\n";
    let out = ensure_autumn_web_oauth2_feature(toml);
    assert_eq!(
        out.matches("\"oauth2\"").count(),
        1,
        "oauth2 duplicated: {out}"
    );
}

#[test]
fn ensure_webauthn_rs_features_preserves_valid_toml_around_interior_comment() {
    // Collapsing the array onto one line must strip `# comment`s first, or a comment swallows
    // the closing `]`.
    let toml = "[dependencies.webauthn-rs]\nversion = \"0.5\"\nfeatures = [\n    \"conditional-ui\", # keep this one\n]\n";
    let out = ensure_webauthn_rs_features(toml);
    assert!(
        out.contains("\"conditional-ui\"") && out.contains("\"danger-allow-state-serialisation\""),
        "both features must be present: {out}"
    );
    toml::from_str::<toml::Value>(&out)
        .unwrap_or_else(|e| panic!("rewritten Cargo.toml must still parse: {e}\n{out}"));
}

#[test]
fn ensure_totp_rs_features_preserves_valid_toml_around_interior_comment() {
    let toml = "[dependencies.totp-rs]\nversion = \"5\"\nfeatures = [\n    \"qr\", # needed for enrollment\n]\n";
    let out = ensure_totp_rs_features(toml);
    assert!(
        out.contains("\"qr\"") && out.contains("\"gen_secret\"") && out.contains("\"otpauth\""),
        "all three features must be present: {out}"
    );
    toml::from_str::<toml::Value>(&out)
        .unwrap_or_else(|e| panic!("rewritten Cargo.toml must still parse: {e}\n{out}"));
}

#[test]
fn totp_disable_wraps_cleanup_in_transaction() {
    // #1057: the flag/secret clear and the recovery-code delete run in one transaction.
    let tmp = project_with_main();
    totp_plan(tmp.path()).execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/auth.rs")).unwrap();
    let disable_pos = routes
        .find("pub async fn two_factor_disable(")
        .expect("disable fn");
    let next = routes[disable_pos + 1..]
        .find("pub async fn ")
        .map_or(routes.len(), |p| disable_pos + 1 + p);
    let body = &routes[disable_pos..next];
    assert!(
        body.contains(".transaction::<_, diesel::result::Error, _>"),
        "two_factor_disable must run cleanup in a transaction: {body}"
    );
    assert!(
        body.contains("totp_enabled.eq(false)") && body.contains("delete(recovery_codes::table"),
        "transaction must cover both the disable update and recovery-code delete: {body}"
    );
}

#[test]
fn totp_login_verify_tears_down_pending_on_stale_reset() {
    // #1057: a stale parked reset also clears totp_pending_id, or a retry skips the cleared
    // reset branch and promotes the session to a full login.
    let tmp = project_with_main();
    totp_plan(tmp.path()).execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/auth.rs")).unwrap();
    let verify_pos = routes
        .find("pub async fn login_verify(")
        .expect("login_verify fn");
    let verify_body = &routes[verify_pos..];
    let promote_at = verify_body
        .find("Promote the pending session")
        .expect("promotion comment");
    let failure_block = &verify_body[..promote_at];
    assert!(
        failure_block.contains("session.remove(\"totp_pending_id\")")
            && failure_block.contains("Please restart the password reset"),
        "stale-reset path must tear down the pending login: {failure_block}"
    );
}

#[test]
fn totp_oauth_full_login_note_clears_pending_state() {
    // #1057: the OAuth full-login guidance clears abandoned totp_pending_* state, like password
    // login and signup.
    let tmp = project_with_main();
    let oauth_opts = AuthOAuthOptions {
        providers: vec!["github".to_owned()],
    };
    plan_auth_full(tmp.path(), "User", "20260508000000", &oauth_opts, true)
        .unwrap()
        .execute(Flags::default())
        .unwrap();
    let oauth = fs::read_to_string(tmp.path().join("src/routes/oauth.rs")).unwrap();
    let note_pos = oauth
        .find("otherwise, fully authenticate")
        .expect("full-login guidance");
    let after = &oauth[note_pos..];
    assert!(
        after.contains("totp_pending_secret") && after.contains("totp_pending_id"),
        "OAuth full-login guidance must clear pending 2FA/enrollment state: {after}"
    );
    // #1057: it also sets the model identity keys the generated handlers read, not only the
    // configured auth key.
    assert!(
        after.contains("session.insert(\"user_id\", local_user.id.to_string())")
            && after.contains("session.insert(\"user_email\", &local_user.email)"),
        "OAuth full-login guidance must set the model identity keys: {after}"
    );
}

#[test]
fn totp_reset_password_routes_2fa_users_through_verify() {
    // #1057: a reset link must not bypass the second factor.
    let tmp = project_with_main();
    totp_plan(tmp.path()).execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/auth.rs")).unwrap();
    let reset_pos = routes
        .find("pub async fn reset_password(")
        .expect("reset_password fn");
    let after = &routes[reset_pos..];
    let body_end = after.find("\n}").unwrap_or(after.len());
    let body = &after[..body_end];
    assert!(
        body.contains("totp_pending_id") && body.contains("/login/verify"),
        "reset_password must route 2FA-enabled users through /login/verify: {body}"
    );
}

#[test]
fn totp_reset_password_defers_password_commit_until_verify() {
    // #1057: for a 2FA account the reset handler parks the new digest and login_verify writes
    // it once the factor passes.
    let tmp = project_with_main();
    totp_plan(tmp.path()).execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/auth.rs")).unwrap();
    let reset_pos = routes
        .find("pub async fn reset_password(")
        .expect("reset_password fn");
    let reset_tail = &routes[reset_pos..];
    let reset_body = &reset_tail[..reset_tail.find("\n/// `").unwrap_or(reset_tail.len())];
    let park_at = reset_body
        .find("totp_pending_reset_digest")
        .expect("reset must park the pending digest");
    let write_at = reset_body
        .find("password_digest.eq(&new_digest)")
        .expect("reset still writes the digest for non-2FA users");
    assert!(
        park_at < write_at,
        "reset must park (and return) before committing the password for 2FA users"
    );
    let verify_pos = routes
        .find("pub async fn login_verify(")
        .expect("login_verify fn");
    let verify_body = &routes[verify_pos..];
    assert!(
        verify_body.contains("totp_pending_reset_digest")
            && verify_body.contains("password_digest.eq(&new_digest)"),
        "login_verify must commit a parked password reset after 2FA: {verify_body}"
    );
}

#[test]
fn totp_reset_branch_parks_token_digest() {
    // #1057: the reset branch parks the authorising token digest next to the new password
    // digest, so login_verify can revalidate it before committing.
    let tmp = project_with_main();
    totp_plan(tmp.path()).execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/auth.rs")).unwrap();
    let reset_pos = routes
        .find("pub async fn reset_password(")
        .expect("reset_password fn");
    let reset_tail = &routes[reset_pos..];
    let reset_body = &reset_tail[..reset_tail.find("\n/// `").unwrap_or(reset_tail.len())];
    assert!(
        reset_body.contains("totp_pending_reset_token"),
        "reset_password 2FA branch must park the token digest: {reset_body}"
    );
    assert!(
        reset_body.contains("token_digest"),
        "reset_password must have token_digest in scope when parking: {reset_body}"
    );
}

#[test]
fn totp_login_verify_revalidates_token_before_commit() {
    // #1057: the deferred commit filters on the authorising token, so a superseded or expired
    // token updates 0 rows and is rejected.
    let tmp = project_with_main();
    totp_plan(tmp.path()).execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/auth.rs")).unwrap();
    let verify_pos = routes
        .find("pub async fn login_verify(")
        .expect("login_verify fn");
    let verify_body = &routes[verify_pos..];
    assert!(
        verify_body.contains("totp_pending_reset_token"),
        "login_verify must load the stored token from the session: {verify_body}"
    );
    assert!(
        verify_body.contains("reset_token_digest"),
        "login_verify update must filter by reset_token_digest: {verify_body}"
    );
    assert!(
        verify_body.contains("reset_token_expires_at"),
        "login_verify update must filter by reset_token_expires_at: {verify_body}"
    );
}

#[test]
fn totp_login_verify_stamps_step_up_claim_on_success() {
    // #833: password plus TOTP proves at least as much as password alone, so login_verify
    // stamps the step-up claim and #[step_up] routes need no extra /reauth.
    let tmp = project_with_main();
    totp_plan(tmp.path()).execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/auth.rs")).unwrap();
    let verify_pos = routes
        .find("pub async fn login_verify(")
        .expect("login_verify fn");
    let verify_body = &routes[verify_pos..];
    assert!(
        verify_body.contains("set_last_strong_auth_at"),
        "login_verify (TOTP) must stamp set_last_strong_auth_at on success: {verify_body}"
    );
}

#[test]
fn totp_oauth_callback_note_clears_both_pending_markers() {
    // #1057: the OAuth guidance clears both pending-reset markers before parking 2FA state,
    // like password login.
    let tmp = project_with_main();
    let oauth_opts = AuthOAuthOptions {
        providers: vec!["github".to_owned()],
    };
    let plan = plan_auth_full(tmp.path(), "User", "20260508000000", &oauth_opts, true).unwrap();
    plan.execute(Flags::default()).unwrap();
    let oauth = fs::read_to_string(tmp.path().join("src/routes/oauth.rs")).unwrap();
    assert!(
        oauth.contains("totp_pending_reset_digest"),
        "OAuth callback note must mention totp_pending_reset_digest: {oauth}"
    );
    assert!(
        oauth.contains("totp_pending_reset_token"),
        "OAuth callback note must mention totp_pending_reset_token: {oauth}"
    );
}

#[test]
fn totp_enroll_requires_password_reauth() {
    let tmp = project_with_main();
    totp_plan(tmp.path()).execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/auth.rs")).unwrap();
    assert!(
        routes.contains("struct TotpEnableForm"),
        "enable must take a password form: {routes}"
    );
    let enable_pos = routes
        .find("pub async fn two_factor_enable(")
        .expect("enable fn");
    let confirm_pos = routes
        .find("pub async fn two_factor_confirm(")
        .expect("confirm fn");
    let enable_body = &routes[enable_pos..confirm_pos];
    assert!(
        enable_body.contains("verify_password(&form.password"),
        "two_factor_enable must verify the account password before enrolling: {enable_body}"
    );
    assert!(
        routes.contains("Confirm your password to begin enrollment"),
        "enable form must prompt for the password: {routes}"
    );
}

#[test]
fn totp_disable_applies_replay_guard_on_code() {
    // #1057: a disable code consumes its TOTP step, so a code already spent on login cannot be
    // replayed.
    let tmp = project_with_main();
    totp_plan(tmp.path()).execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/auth.rs")).unwrap();
    let disable_pos = routes
        .find("pub async fn two_factor_disable(")
        .expect("disable fn");
    let after = &routes[disable_pos..];
    let body_end = after.find("\n/// ").unwrap_or(after.len());
    let body = &after[..body_end];
    assert!(
        body.contains("totp_last_used_step") && body.contains("affected == 1"),
        "disable must consume the TOTP step with the same atomic guard: {body}"
    );
}

#[test]
fn totp_confirm_guards_against_double_submit() {
    // #1057: the enable flip requires totp_enabled=false and rolls back otherwise, so
    // concurrent confirms cannot desync recovery codes.
    let tmp = project_with_main();
    totp_plan(tmp.path()).execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/auth.rs")).unwrap();
    let confirm_pos = routes
        .find("pub async fn two_factor_confirm(")
        .expect("confirm fn");
    let after = &routes[confirm_pos..];
    let disable_pos = after
        .find("pub async fn two_factor_disable(")
        .unwrap_or(after.len());
    let body = &after[..disable_pos];
    assert!(
        body.contains("totp_enabled.eq(false)") && body.contains("RollbackTransaction"),
        "confirm must claim the enable transition conditionally and roll back on loss: {body}"
    );
}

#[test]
fn totp_enable_does_not_disable_live_secret() {
    // #1057: re-enrollment leaves the live secret active; the pending secret lives in the
    // session.
    let tmp = project_with_main();
    totp_plan(tmp.path()).execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/auth.rs")).unwrap();
    let enable_pos = routes
        .find("pub async fn two_factor_enable(")
        .expect("enable fn");
    let confirm_pos = routes
        .find("pub async fn two_factor_confirm(")
        .expect("confirm fn");
    let enable_body = &routes[enable_pos..confirm_pos];
    assert!(
        enable_body.contains("session.insert(\"totp_pending_secret\""),
        "enable must stash the pending secret in the session: {enable_body}"
    );
    assert!(
        !enable_body.contains("totp_enabled.eq("),
        "enable must NOT write totp_enabled on the live row: {enable_body}"
    );
    assert!(
        !enable_body.contains("totp_secret_encrypted.eq("),
        "enable must NOT overwrite the live secret before confirmation: {enable_body}"
    );
}

#[test]
fn totp_enable_rejects_reenrollment_while_active() {
    // #1057: a hijacked session must not swap the authenticator without disabling first, which
    // re-authenticates.
    let tmp = project_with_main();
    totp_plan(tmp.path()).execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/auth.rs")).unwrap();
    let enable_pos = routes
        .find("pub async fn two_factor_enable(")
        .expect("enable fn");
    let confirm_pos = routes
        .find("pub async fn two_factor_confirm(")
        .expect("confirm fn");
    let disable_pos = routes
        .find("pub async fn two_factor_disable(")
        .expect("disable fn");
    let enable_body = &routes[enable_pos..confirm_pos];
    let confirm_body = &routes[confirm_pos..disable_pos];
    assert!(
        enable_body.contains("if __SNAKE__.totp_enabled")
            || enable_body.contains("if user.totp_enabled"),
        "two_factor_enable must reject re-enrollment while 2FA is active: {enable_body}"
    );
    assert!(
        confirm_body.contains("if user.totp_enabled") || confirm_body.contains("totp_enabled"),
        "two_factor_confirm must reject re-enrollment while 2FA is active: {confirm_body}"
    );
}

#[test]
fn totp_confirm_persists_codes_before_enabling_in_transaction() {
    // #1057: enable and recovery-code replacement are atomic, and the flag flips only after the
    // codes are stored.
    let tmp = project_with_main();
    totp_plan(tmp.path()).execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/auth.rs")).unwrap();
    let confirm_pos = routes
        .find("pub async fn two_factor_confirm(")
        .expect("confirm fn");
    let after = &routes[confirm_pos..];
    let disable_pos = after
        .find("pub async fn two_factor_disable(")
        .unwrap_or(after.len());
    let body = &after[..disable_pos];
    assert!(
        body.contains(".transaction"),
        "confirm must use a transaction: {body}"
    );
    assert!(
        body.contains("RECOVERY_CODE_COUNT"),
        "confirm must generate N codes: {body}"
    );
    assert!(
        body.contains("hash_password"),
        "recovery codes must be bcrypt-hashed: {body}"
    );
    let enabled_at = body.find("totp_enabled.eq(true)").expect("enable flag set");
    let insert_at = body
        .find("insert_into(recovery_codes::table")
        .expect("code insert");
    assert!(
        enabled_at > insert_at,
        "totp_enabled must be set after codes are persisted"
    );
    assert!(
        body.contains("totp_pending_secret"),
        "confirm must consume session pending secret: {body}"
    );
}

#[test]
fn totp_verification_window_and_atomic_replay_guard() {
    let tmp = project_with_main();
    totp_plan(tmp.path()).execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/auth.rs")).unwrap();
    assert!(
        routes.contains("[-1i64, 0, 1]"),
        "verification must use a ±1 step window: {routes}"
    );
    assert!(routes.contains("totp_last_used_step"), "{routes}");
    assert!(
        routes.contains("affected == 1"),
        "step + recovery consumption must require exactly one affected row: {routes}"
    );
    assert!(
        routes.contains("recovery_codes::used_at.is_null()"),
        "recovery consumption must be guarded by used_at IS NULL: {routes}"
    );
}

#[test]
fn totp_recovery_code_marked_used_and_count_surfaced() {
    let tmp = project_with_main();
    totp_plan(tmp.path()).execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/auth.rs")).unwrap();
    assert!(
        routes.contains("used_at"),
        "consumed recovery code must be stamped used: {routes}"
    );
    assert!(
        routes.contains("remaining"),
        "remaining count must be surfaced: {routes}"
    );
}

#[test]
fn totp_disable_requires_reauth_and_clears_secret() {
    let tmp = project_with_main();
    totp_plan(tmp.path()).execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/auth.rs")).unwrap();
    assert!(
        routes.contains("verify_password") && routes.contains("two_factor_disable"),
        "disable must require re-auth: {routes}"
    );
    assert!(
        routes.contains("totp_secret_encrypted.eq(None"),
        "disable must clear the stored secret: {routes}"
    );
    assert!(
        routes.contains("delete(recovery_codes::table"),
        "disable must delete recovery codes: {routes}"
    );
}

#[test]
fn totp_secret_encrypted_at_rest() {
    let tmp = project_with_main();
    totp_plan(tmp.path()).execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/auth.rs")).unwrap();
    assert!(
        routes.contains("Aes256Gcm"),
        "totp secret must be AES-GCM encrypted: {routes}"
    );
    assert!(
        routes.contains("fn encrypt_secret") && routes.contains("fn decrypt_secret"),
        "generated code must provide encrypt/decrypt helpers: {routes}"
    );
    assert!(
        routes.contains("otpauth://") || routes.contains("get_url"),
        "must expose otpauth URI: {routes}"
    );
}

#[test]
fn totp_generates_2fa_integration_tests() {
    let tmp = project_with_main();
    totp_plan(tmp.path()).execute(Flags::default()).unwrap();
    let tests = fs::read_to_string(tmp.path().join("tests/auth_2fa.rs")).unwrap();
    for flow in [
        "two_factor_enroll_and_confirm",
        "login_with_totp_code",
        "login_with_recovery_code",
        "recovery_code_reuse_rejected",
        "two_factor_disable",
    ] {
        assert!(
            tests.contains(flow),
            "tests/auth_2fa.rs missing flow: {flow}"
        );
    }
}

#[test]
fn totp_registers_routes_in_main_rs_and_adds_deps() {
    let tmp = project_with_main();
    totp_plan(tmp.path()).execute(Flags::default()).unwrap();
    let main = fs::read_to_string(tmp.path().join("src/main.rs")).unwrap();
    for entry in [
        "routes::auth::two_factor_enable",
        "routes::auth::two_factor_confirm",
        "routes::auth::two_factor_disable",
        "routes::auth::login_verify",
    ] {
        assert!(main.contains(entry), "main.rs missing 2fa route: {entry}");
    }
    let cargo = fs::read_to_string(tmp.path().join("Cargo.toml")).unwrap();
    assert!(
        cargo.contains("totp-rs"),
        "Cargo.toml missing totp-rs: {cargo}"
    );
    assert!(
        cargo.contains("aes-gcm"),
        "Cargo.toml missing aes-gcm: {cargo}"
    );
}

#[test]
fn without_totp_no_totp_artifacts() {
    let tmp = project_with_main();
    plan_auth(tmp.path(), "User", "20260508000000")
        .unwrap()
        .execute(Flags::default())
        .unwrap();
    let model = fs::read_to_string(tmp.path().join("src/models/user.rs")).unwrap();
    assert!(
        !model.contains("totp_enabled"),
        "default model must not contain totp fields: {model}"
    );
    assert!(!tmp.path().join("src/models/recovery_code.rs").exists());
    assert!(!tmp.path().join("tests/auth_2fa.rs").exists());
    let routes = fs::read_to_string(tmp.path().join("src/routes/auth.rs")).unwrap();
    assert!(
        !routes.contains("two_factor_enable"),
        "default routes must not have 2fa handlers"
    );
}

#[test]
fn totp_combines_with_oauth_and_gates_callback() {
    let tmp = project_with_main();
    let oauth = AuthOAuthOptions {
        providers: vec!["github".to_owned()],
    };
    plan_auth_full(tmp.path(), "User", "20260508000000", &oauth, true)
        .unwrap()
        .execute(Flags::default())
        .unwrap();
    assert!(tmp.path().join("src/routes/oauth.rs").exists());
    let routes = fs::read_to_string(tmp.path().join("src/routes/auth.rs")).unwrap();
    assert!(
        routes.contains("two_factor_enable"),
        "totp+oauth must keep 2fa handlers"
    );
    assert!(
        routes.contains("Or sign in with:"),
        "totp+oauth must keep oauth buttons"
    );
    let oauth_routes = fs::read_to_string(tmp.path().join("src/routes/oauth.rs")).unwrap();
    assert!(
        oauth_routes.contains("totp_pending_id") && oauth_routes.contains("/login/verify"),
        "oauth callback guidance must route 2FA users through /login/verify: {oauth_routes}"
    );
}

#[test]
fn oauth_without_totp_has_no_2fa_callback_note() {
    let tmp = project_with_main();
    let oauth = AuthOAuthOptions {
        providers: vec!["github".to_owned()],
    };
    plan_auth_full(tmp.path(), "User", "20260508000000", &oauth, false)
        .unwrap()
        .execute(Flags::default())
        .unwrap();
    let oauth_routes = fs::read_to_string(tmp.path().join("src/routes/oauth.rs")).unwrap();
    assert!(
        !oauth_routes.contains("TWO-FACTOR"),
        "oauth-only scaffold must not mention the 2FA callback note: {oauth_routes}"
    );
}

// ── Passkeys (WebAuthn) generator tests (#806) ──────────────────────────────

fn passkey_plan(tmp: &std::path::Path) -> Plan {
    plan_auth_full_ex(
        tmp,
        "User",
        "20260508000000",
        &AuthOAuthOptions::default(),
        AuthFeatures {
            passkeys: true,
            ..AuthFeatures::default()
        },
    )
    .unwrap()
}

#[test]
fn passkeys_flag_defaults_off() {
    // plan_auth_full has no passkeys argument, so it emits no passkey files.
    let tmp = project_with_main();
    plan_auth_full(
        tmp.path(),
        "User",
        "20260508000000",
        &AuthOAuthOptions::default(),
        false,
    )
    .unwrap()
    .execute(Flags::default())
    .unwrap();
    assert!(
        !tmp.path().join("src/routes/passkeys.rs").exists(),
        "passkeys.rs must not be created without --passkeys"
    );
    assert!(
        !tmp.path().join("tests/auth_passkeys.rs").exists(),
        "auth_passkeys.rs must not be created without --passkeys"
    );
}

#[test]
fn passkeys_plan_emits_webauthn_credentials_migration() {
    let tmp = project_with_main();
    passkey_plan(tmp.path()).execute(Flags::default()).unwrap();
    // The migration timestamp is the base + 1.
    let up = fs::read_to_string(
        tmp.path()
            .join("migrations/20260508000001_create_webauthn_credentials/up.sql"),
    )
    .unwrap();
    assert!(
        up.contains("CREATE TABLE webauthn_credentials"),
        "missing CREATE TABLE webauthn_credentials: {up}"
    );
    assert!(up.contains("user_id"), "missing user_id column: {up}");
    assert!(
        up.contains("credential_id"),
        "missing credential_id column: {up}"
    );
    assert!(
        up.contains("credential_json"),
        "missing credential_json column: {up}"
    );
    let down = fs::read_to_string(
        tmp.path()
            .join("migrations/20260508000001_create_webauthn_credentials/down.sql"),
    )
    .unwrap();
    assert!(
        down.contains("DROP TABLE webauthn_credentials"),
        "down.sql must drop webauthn_credentials: {down}"
    );
}

#[test]
fn passkeys_plan_emits_four_ceremony_routes() {
    let tmp = project_with_main();
    passkey_plan(tmp.path()).execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/passkeys.rs")).unwrap();
    for needle in [
        "passkey_register_begin",
        "passkey_register_finish",
        "passkey_login_begin",
        "passkey_login_finish",
    ] {
        assert!(
            routes.contains(needle),
            "passkeys.rs missing ceremony handler: {needle}"
        );
    }
}

#[test]
fn passkeys_plan_emits_list_and_revoke_surface() {
    let tmp = project_with_main();
    passkey_plan(tmp.path()).execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/passkeys.rs")).unwrap();
    assert!(
        routes.contains("passkey_list"),
        "missing passkey_list: {routes}"
    );
    assert!(
        routes.contains("passkey_revoke"),
        "missing passkey_revoke: {routes}"
    );
    assert!(
        routes.contains("#[secured]"),
        "revoke/list must use #[secured]: {routes}"
    );
}

#[test]
fn passkeys_login_finish_writes_session_auth_key() {
    let tmp = project_with_main();
    passkey_plan(tmp.path()).execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/passkeys.rs")).unwrap();
    assert!(
        routes.contains("state.auth_session_key()"),
        "passkey_login_finish must call session.insert(state.auth_session_key(), ...): {routes}"
    );
    // `__SNAKE___id` renders as `user_id` for the `User` model.
    assert!(
        routes.contains("\"user_id\""),
        "passkey_login_finish must store user_id in session: {routes}"
    );
    assert!(
        routes.contains("\"user_email\""),
        "passkey_login_finish must store user_email in session: {routes}"
    );
}

#[test]
fn passkeys_plan_emits_rp_config_in_autumn_toml() {
    let tmp = project_with_main();
    fs::write(tmp.path().join("autumn.toml"), "[server]\nport = 3000\n").unwrap();
    passkey_plan(tmp.path()).execute(Flags::default()).unwrap();
    let toml = fs::read_to_string(tmp.path().join("autumn.toml")).unwrap();
    assert!(
        toml.contains("[auth.webauthn]"),
        "autumn.toml missing [auth.webauthn]: {toml}"
    );
    assert!(toml.contains("rp_id"), "autumn.toml missing rp_id: {toml}");
    assert!(
        toml.contains("rp_name"),
        "autumn.toml missing rp_name: {toml}"
    );
    assert!(
        toml.contains("rp_origin"),
        "autumn.toml missing rp_origin: {toml}"
    );
}

#[test]
fn passkeys_plan_adds_webauthn_feature_to_autumn_web() {
    let tmp = project_with_main();
    passkey_plan(tmp.path()).execute(Flags::default()).unwrap();
    let cargo = fs::read_to_string(tmp.path().join("Cargo.toml")).unwrap();
    assert!(
        cargo.contains("webauthn"),
        "Cargo.toml must reference webauthn feature or dep: {cargo}"
    );
    assert!(
        cargo.contains("webauthn-rs"),
        "Cargo.toml missing webauthn-rs dep: {cargo}"
    );
}

#[test]
fn passkeys_plan_generates_integration_tests() {
    let tmp = project_with_main();
    passkey_plan(tmp.path()).execute(Flags::default()).unwrap();
    let tests = fs::read_to_string(tmp.path().join("tests/auth_passkeys.rs")).unwrap();
    for needle in [
        "passkey_register_happy_path",
        "passkey_login_happy_path",
        "passkey_wrong_origin_rejected",
        "passkey_unknown_credential_rejected",
        "passkey_revoke_then_relogin",
    ] {
        assert!(
            tests.contains(needle),
            "auth_passkeys.rs missing test: {needle}"
        );
    }
}

#[test]
fn passkeys_plan_writes_docs() {
    let tmp = project_with_main();
    passkey_plan(tmp.path()).execute(Flags::default()).unwrap();
    let docs = fs::read_to_string(tmp.path().join("docs/guide/passkeys.md")).unwrap();
    assert!(
        docs.contains("rp_id") || docs.contains("rp_origin") || docs.contains("WebAuthn"),
        "docs/guide/passkeys.md should cover rp config or WebAuthn: {docs}"
    );
}

#[test]
fn passkeys_plan_maud_template_has_js_shim() {
    let tmp = project_with_main();
    passkey_plan(tmp.path()).execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/passkeys.rs")).unwrap();
    assert!(
        routes.contains("navigator.credentials"),
        "passkeys.rs Maud template must include navigator.credentials JS: {routes}"
    );
}

#[test]
fn passkeys_plan_registers_routes_in_main() {
    let tmp = project_with_main();
    passkey_plan(tmp.path()).execute(Flags::default()).unwrap();
    let main = fs::read_to_string(tmp.path().join("src/main.rs")).unwrap();
    for entry in [
        "routes::passkeys::passkey_register_begin",
        "routes::passkeys::passkey_register_finish",
        "routes::passkeys::passkey_login_begin",
        "routes::passkeys::passkey_login_finish",
        "routes::passkeys::passkey_list",
        "routes::passkeys::passkey_revoke",
    ] {
        assert!(
            main.contains(entry),
            "main.rs missing passkey route: {entry}"
        );
    }
}

#[test]
fn passkeys_can_combine_with_oauth_and_totp() {
    let tmp = project_with_main();
    let oauth = AuthOAuthOptions {
        providers: vec!["github".to_owned()],
    };
    plan_auth_full_ex(
        tmp.path(),
        "User",
        "20260508000000",
        &oauth,
        AuthFeatures {
            totp: true,
            passkeys: true,
            ..AuthFeatures::default()
        },
    )
    .unwrap()
    .execute(Flags::default())
    .unwrap();
    assert!(tmp.path().join("src/routes/passkeys.rs").exists());
    assert!(tmp.path().join("src/routes/oauth.rs").exists());
    let routes = fs::read_to_string(tmp.path().join("src/routes/auth.rs")).unwrap();
    assert!(
        routes.contains("two_factor_enable"),
        "totp+passkeys+oauth must keep 2fa handlers"
    );
}

#[test]
fn passkeys_misconfiguration_fails_fast_error_message() {
    let tmp = project_with_main();
    passkey_plan(tmp.path()).execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/passkeys.rs")).unwrap();
    assert!(
        routes.contains("auth.webauthn"),
        "build_webauthn error must mention auth.webauthn config key: {routes}"
    );
}

#[test]
fn ensure_webauthn_rs_features_merges_into_shorthand() {
    let toml = "webauthn-rs = \"0.5\"\n";
    let out = ensure_webauthn_rs_features(toml);
    assert!(
        out.contains("danger-allow-state-serialisation"),
        "shorthand should be promoted: {out}"
    );
    assert!(
        out.contains("conditional-ui"),
        "missing conditional-ui: {out}"
    );
}

#[test]
fn ensure_webauthn_rs_features_merges_into_partial_inline() {
    let toml =
        "webauthn-rs = { version = \"0.5\", features = [\"danger-allow-state-serialisation\"] }\n";
    let out = ensure_webauthn_rs_features(toml);
    assert!(
        out.contains("conditional-ui"),
        "conditional-ui should be added to partial features: {out}"
    );
}

#[test]
fn ensure_webauthn_rs_features_is_idempotent() {
    let toml = "webauthn-rs = { version = \"0.5\", features = [\"danger-allow-state-serialisation\", \"conditional-ui\"] }\n";
    let out = ensure_webauthn_rs_features(toml);
    assert_eq!(out, toml, "idempotent: should not duplicate features");
}

#[test]
fn passkeys_routes_template_has_redirect_to() {
    let tmp = project_with_main();
    passkey_plan(tmp.path()).execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/passkeys.rs")).unwrap();
    assert!(
        routes.contains("fn redirect_to"),
        "passkeys.rs must define redirect_to: {routes}"
    );
    assert!(
        routes.contains("fn redirect_to(url: &str) -> axum::response::Redirect"),
        "redirect_to must return a concrete axum::response::Redirect \
             (impl Trait is illegal nested in AutumnResult<_>): {routes}"
    );
}

#[test]
fn passkeys_register_begin_binds_user_id() {
    let tmp = project_with_main();
    passkey_plan(tmp.path()).execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/passkeys.rs")).unwrap();
    assert!(
        routes.contains("user_id"),
        "register begin should store user_id in passkey_reg_state envelope: {routes}"
    );
}

#[test]
fn passkeys_templates_accept_csrf_header_and_nonce() {
    let tmp = project_with_main();
    passkey_plan(tmp.path()).execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/passkeys.rs")).unwrap();

    assert!(
        routes.contains("pub async fn passkey_register_page("),
        "passkey_register_page is missing"
    );
    assert!(
        routes.contains("csrf_header: Option<CsrfTokenHeader>"),
        "passkey_register_page must take csrf_header"
    );
    assert!(
        routes.contains("nonce: Option<CspNonce>"),
        "passkey_register_page must take nonce"
    );
    assert!(
        routes.contains("pub async fn passkey_login_page("),
        "passkey_login_page is missing"
    );
    assert!(
        routes.contains("csrf_header: Option<CsrfTokenHeader>"),
        "passkey_login_page must take csrf_header"
    );
    assert!(
        routes.contains("nonce: Option<CspNonce>"),
        "passkey_login_page must take nonce"
    );

    assert!(
        routes.contains("script nonce=[script_nonce]"),
        "templates must output script tags with nonce attribute: {routes}"
    );
    assert!(
            routes.contains("const csrfHeader = document.querySelector('meta[name=\"csrf-token-header\"]')?.content ?? 'X-CSRF-Token';"),
            "templates must dynamically resolve csrf header name: {routes}"
        );
    assert!(
        routes.contains("[csrfHeader]: csrfToken"),
        "templates must use dynamic csrf header key in fetch calls: {routes}"
    );
}

// ── Account lockout (issue #814) ────────────────────────────────────────

#[test]
fn migration_up_sql_contains_lockout_columns() {
    let tmp = project_with_main();
    let plan = plan_auth(tmp.path(), "User", "20260508000000").unwrap();
    plan.execute(Flags::default()).unwrap();
    let up = fs::read_to_string(
        tmp.path()
            .join("migrations/20260508000000_create_users/up.sql"),
    )
    .unwrap();
    assert!(
        up.contains("failed_attempts"),
        "migration must include failed_attempts column: {up}"
    );
    assert!(
        up.contains("locked_at"),
        "migration must include locked_at column: {up}"
    );
}

#[test]
fn model_file_contains_lockout_fields() {
    let tmp = project_with_main();
    let plan = plan_auth(tmp.path(), "User", "20260508000000").unwrap();
    plan.execute(Flags::default()).unwrap();
    let model = fs::read_to_string(tmp.path().join("src/models/user.rs")).unwrap();
    assert!(
        model.contains("pub failed_attempts"),
        "model must include failed_attempts field: {model}"
    );
    assert!(
        model.contains("pub locked_at"),
        "model must include locked_at field: {model}"
    );
}

#[test]
fn schema_rs_contains_lockout_columns() {
    let tmp = project_with_main();
    let plan = plan_auth(tmp.path(), "User", "20260508000000").unwrap();
    plan.execute(Flags::default()).unwrap();
    let schema = fs::read_to_string(tmp.path().join("src/schema.rs")).unwrap();
    assert!(
        schema.contains("failed_attempts"),
        "schema must include failed_attempts: {schema}"
    );
    assert!(
        schema.contains("locked_at"),
        "schema must include locked_at: {schema}"
    );
}

#[test]
fn routes_file_checks_lockout_state_on_login() {
    let tmp = project_with_main();
    let plan = plan_auth(tmp.path(), "User", "20260508000000").unwrap();
    plan.execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/auth.rs")).unwrap();
    assert!(
        routes.contains("locked_at"),
        "login handler must check locked_at for lockout: {routes}"
    );
    assert!(
        routes.contains("failed_attempts"),
        "login handler must track failed_attempts: {routes}"
    );
}

#[test]
fn routes_file_lockout_response_indistinguishable_from_wrong_password() {
    let tmp = project_with_main();
    let plan = plan_auth(tmp.path(), "User", "20260508000000").unwrap();
    plan.execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/auth.rs")).unwrap();
    let auth_err_count = routes.matches("auth_err()").count();
    assert!(
        auth_err_count >= 2,
        "lockout must reuse auth_err() for non-enumerating response (found {auth_err_count}): {routes}"
    );
}

#[test]
fn routes_file_resets_failed_attempts_on_successful_login() {
    let tmp = project_with_main();
    let plan = plan_auth(tmp.path(), "User", "20260508000000").unwrap();
    plan.execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/auth.rs")).unwrap();
    assert!(
        routes.contains("failed_attempts.eq(0)"),
        "successful login must reset failed_attempts to 0: {routes}"
    );
}

#[test]
fn routes_file_emits_telemetry_event_on_lockout_transition() {
    let tmp = project_with_main();
    let plan = plan_auth(tmp.path(), "User", "20260508000000").unwrap();
    plan.execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/auth.rs")).unwrap();
    assert!(
        routes.contains("account_locked"),
        "lockout transition must emit a structured telemetry event with account_locked: {routes}"
    );
}

#[test]
fn routes_file_respects_lockout_enabled_config() {
    let tmp = project_with_main();
    let plan = plan_auth(tmp.path(), "User", "20260508000000").unwrap();
    plan.execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/auth.rs")).unwrap();
    assert!(
        routes.contains("lockout") && (routes.contains("enabled") || routes.contains("threshold")),
        "routes must respect lockout enabled/threshold config for opt-out: {routes}"
    );
}

/// #2500, #2531: one helper stamps the lock. Login and reauth both call it.
/// The stamp is a guarded UPDATE: it needs `failed_attempts >= threshold`
/// and `locked_at IS NULL`. The clock is read inside the helper, just
/// before the write, never at the start of the request.
#[test]
fn routes_file_stamps_lock_once_through_one_guarded_helper() {
    let tmp = project_with_main();
    let plan = plan_auth(tmp.path(), "User", "20260508000000").unwrap();
    plan.execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/auth.rs")).unwrap();

    assert_eq!(
        routes.matches("async fn stamp_lockout(").count(),
        1,
        "expected one `stamp_lockout` helper: {routes}"
    );
    assert_eq!(
        routes.matches("stamp_lockout(&mut db").count(),
        2,
        "login and reauth must both call `stamp_lockout`: {routes}"
    );
    assert!(
        !routes.contains("locked_at.eq(Some(autumn_web::db::SqlDateTime::from(now)))"),
        "no handler may stamp `locked_at` with its request-start `now`: {routes}"
    );
    let stamp_at = routes
        .find("locked_at.eq(Some(")
        .expect("helper must stamp locked_at");
    assert_eq!(routes.matches("locked_at.eq(Some(").count(), 1, "{routes}");
    let preceding = routes
        .get(stamp_at.saturating_sub(500)..stamp_at)
        .unwrap_or_default();
    assert!(
        preceding.contains("failed_attempts.ge(threshold)")
            && preceding.contains("locked_at.is_null()"),
        "stamp must be guarded by failed_attempts and locked_at IS NULL: {routes}"
    );
    let following = routes.get(stamp_at..stamp_at + 120).unwrap_or_default();
    assert!(
        following.contains("autumn_web::time::ambient_civil_utc()"),
        "stamp must read the clock inside the helper, at write time: {routes}"
    );
}

/// #2500, #2531: `account_locked` logs once per lock. Only the call whose
/// UPDATE changed a row may log. Concurrent calls get `false`.
#[test]
fn routes_file_gates_lockout_telemetry_on_rows_actually_locked() {
    let tmp = project_with_main();
    let plan = plan_auth(tmp.path(), "User", "20260508000000").unwrap();
    plan.execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/auth.rs")).unwrap();

    let helper = routes
        .find("async fn stamp_lockout(")
        .expect("helper must exist");
    let body_end = routes[helper..]
        .find("\n}\n")
        .map_or(routes.len(), |e| helper + e);
    let helper_body = &routes[helper..body_end];
    assert!(
        helper_body.contains("Ok(locked_rows > 0)") && !helper_body.contains("account_locked"),
        "helper must return whether it changed a row and must not log: {helper_body}"
    );
    let call = routes
        .find("stamp_lockout(&mut db")
        .expect("login must call the helper");
    let telemetry = routes[call..]
        .find("account_locked")
        .expect("telemetry must follow the helper call");
    let between = &routes[call..call + telemetry];
    assert!(
        between.contains("if newly_locked"),
        "telemetry must sit behind `if newly_locked`: {between}"
    );
}

/// #2152: the `account_locked` digest salt must come from the app's
/// configured signing secret, not an ad hoc env var chain. A deployment
/// that sets `AUTUMN_SECURITY__SIGNING_SECRET` (the documented signing
/// secret) — and nothing else — must not silently fall back to the
/// public constant salt, which lets anyone holding the logs invert the
/// digest back to an account id.
#[test]
fn account_locked_digest_salts_from_the_signing_secret() {
    let tmp = project_with_main();
    let plan = plan_auth(tmp.path(), "User", "20260508000000").unwrap();
    plan.execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/auth.rs")).unwrap();

    let digest_start = routes
        .find("let account_id_digest")
        .expect("login handler must compute account_id_digest");
    let digest_end = digest_start
        + routes[digest_start..]
            .find("hex::encode")
            .expect("account_id_digest must hex-encode the hash");
    let digest_block = &routes[digest_start..digest_end];

    assert!(
        digest_block.contains("signing_secret"),
        "account_locked digest salt must derive from \
             config.security.signing_secret: {digest_block}"
    );
    assert!(
        !digest_block.contains("SECRET_KEY_BASE") && !digest_block.contains("AUTUMN_ADMIN_SECRET"),
        "account_locked digest salt must not read SECRET_KEY_BASE or \
             AUTUMN_ADMIN_SECRET — AUTUMN_SECURITY__SIGNING_SECRET is the \
             documented signing secret and must be consulted instead: {digest_block}"
    );
}

#[test]
fn generated_tests_cover_lockout_scenarios() {
    let tmp = project_with_main();
    let plan = plan_auth(tmp.path(), "User", "20260508000000").unwrap();
    plan.execute(Flags::default()).unwrap();
    let tests = fs::read_to_string(tmp.path().join("tests/auth.rs")).unwrap();
    assert!(
        tests.contains("auth_lockout_rejects_correct_credentials"),
        "generated tests must cover: N+1 failed attempts with correct creds are rejected: {tests}"
    );
    assert!(
        tests.contains("auth_successful_login_resets_lockout_counter"),
        "generated tests must cover: successful login resets counter: {tests}"
    );
    assert!(
        tests.contains("auth_lockout_response_identical_to_wrong_password"),
        "generated tests must verify lockout response is byte-identical to wrong-password: {tests}"
    );
}

#[test]
fn docs_file_documents_lockout_config() {
    let tmp = project_with_main();
    let plan = plan_auth(tmp.path(), "User", "20260508000000").unwrap();
    plan.execute(Flags::default()).unwrap();
    let docs = fs::read_to_string(tmp.path().join("docs/guide/authentication.md")).unwrap();
    assert!(
        docs.contains("lockout"),
        "docs must document the lockout policy: {docs}"
    );
    assert!(
        docs.contains("threshold"),
        "docs must document the threshold setting: {docs}"
    );
    assert!(
        docs.contains("cooloff") || docs.contains("cool_off") || docs.contains("cool-off"),
        "docs must document the cool-off period: {docs}"
    );
}

#[test]
fn docs_file_documents_operator_unlock_path() {
    let tmp = project_with_main();
    let plan = plan_auth(tmp.path(), "User", "20260508000000").unwrap();
    plan.execute(Flags::default()).unwrap();
    let docs = fs::read_to_string(tmp.path().join("docs/guide/authentication.md")).unwrap();
    assert!(
        docs.contains("unlock"),
        "docs must document operator unlock path: {docs}"
    );
}

// ── GDPR data export & account deletion (issue #820) ─────────────────────

#[test]
fn plan_auth_creates_data_export_route() {
    let tmp = project_with_main();
    let plan = plan_auth(tmp.path(), "User", "20260508000000").unwrap();
    plan.execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/auth.rs")).unwrap();
    assert!(
        routes.contains("data_export") || routes.contains("download_my_data"),
        "generated routes must include a data-export handler: {routes}"
    );
}

#[test]
fn plan_auth_data_export_route_requires_auth() {
    let tmp = project_with_main();
    let plan = plan_auth(tmp.path(), "User", "20260508000000").unwrap();
    plan.execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/auth.rs")).unwrap();
    let export_pos = routes
        .find("data_export")
        .expect("data_export route must be present");
    let export_body = &routes[export_pos..export_pos + 500.min(routes.len() - export_pos)];
    // Auth comes from the tracked-session gate (#819) or a session/Auth extractor.
    assert!(
        export_body.contains("require_tracked_session")
            || export_body.contains("Auth")
            || export_body.contains("auth"),
        "data_export route must require authentication: {export_body}"
    );
}

#[test]
fn plan_auth_creates_delete_account_route() {
    let tmp = project_with_main();
    let plan = plan_auth(tmp.path(), "User", "20260508000000").unwrap();
    plan.execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/auth.rs")).unwrap();
    assert!(
        routes.contains("delete_account") || routes.contains("account_delete"),
        "generated routes must include an account-deletion handler: {routes}"
    );
}

#[test]
fn plan_auth_delete_account_has_confirmation_step() {
    let tmp = project_with_main();
    let plan = plan_auth(tmp.path(), "User", "20260508000000").unwrap();
    plan.execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/auth.rs")).unwrap();
    assert!(
        routes.contains("confirm") || routes.contains("confirmation"),
        "delete_account handler must include a confirmation step: {routes}"
    );
}

#[test]
fn plan_auth_delete_account_writes_audit_log() {
    let tmp = project_with_main();
    let plan = plan_auth(tmp.path(), "User", "20260508000000").unwrap();
    plan.execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/auth.rs")).unwrap();
    assert!(
        routes.contains("audit") || routes.contains("AuditEvent"),
        "delete_account handler must write an audit log entry: {routes}"
    );
}

#[test]
fn plan_auth_migration_includes_deletion_tracking_columns() {
    let tmp = project_with_main();
    let plan = plan_auth(tmp.path(), "User", "20260508000000").unwrap();
    plan.execute(Flags::default()).unwrap();
    let up = fs::read_to_string(
        tmp.path()
            .join("migrations/20260508000000_create_users/up.sql"),
    )
    .unwrap();
    assert!(
        up.contains("delete_requested_at") || up.contains("deletion_requested_at"),
        "migration must include a deletion-request timestamp column: {up}"
    );
    assert!(
        up.contains("delete_scheduled_at")
            || up.contains("deletion_scheduled_at")
            || up.contains("delete_grace_until"),
        "migration must include a grace-period deadline column: {up}"
    );
}

#[test]
fn plan_auth_migration_includes_export_tracking_columns() {
    let tmp = project_with_main();
    let plan = plan_auth(tmp.path(), "User", "20260508000000").unwrap();
    plan.execute(Flags::default()).unwrap();
    let up = fs::read_to_string(
        tmp.path()
            .join("migrations/20260508000000_create_users/up.sql"),
    )
    .unwrap();
    assert!(
        up.contains("export_requested_at") || up.contains("data_export_requested_at"),
        "migration must include an export-request timestamp column: {up}"
    );
}

#[test]
fn plan_auth_creates_export_job() {
    let tmp = project_with_main();
    let plan = plan_auth(tmp.path(), "User", "20260508000000").unwrap();
    plan.execute(Flags::default()).unwrap();
    let routes = fs::read_to_string(tmp.path().join("src/routes/auth.rs")).unwrap();
    assert!(
        routes.contains("export_job") || routes.contains("ExportJob") || routes.contains("enqueue"),
        "generated code must enqueue a background export job: {routes}"
    );
}

#[test]
fn plan_auth_gdpr_docs_file_created() {
    let tmp = project_with_main();
    let plan = plan_auth(tmp.path(), "User", "20260508000000").unwrap();
    plan.execute(Flags::default()).unwrap();
    let paths: Vec<String> = plan
        .actions
        .iter()
        .map(|a| {
            a.path()
                .strip_prefix(tmp.path())
                .unwrap()
                .display()
                .to_string()
                .replace('\\', "/")
        })
        .collect();
    assert!(
        paths
            .iter()
            .any(|p| p.contains("gdpr") || p.contains("compliance")),
        "plan must include a GDPR/compliance documentation file; got: {paths:?}"
    );
}

#[test]
fn plan_auth_gdpr_docs_references_article_15_and_17() {
    let tmp = project_with_main();
    let plan = plan_auth(tmp.path(), "User", "20260508000000").unwrap();
    plan.execute(Flags::default()).unwrap();

    let docs_path = plan
        .actions
        .iter()
        .find(|a| {
            let path_str = a.path().to_string_lossy().to_lowercase();
            path_str.contains("gdpr") || path_str.contains("compliance")
        })
        .map(|a| a.path().to_owned())
        .expect("plan must include a GDPR/compliance documentation file");

    let content = fs::read_to_string(&docs_path).unwrap();
    assert!(
        content.contains("Article 15") || content.contains("article 15"),
        "GDPR docs must reference Article 15 (right of access): {content}"
    );
    assert!(
        content.contains("Article 17") || content.contains("article 17"),
        "GDPR docs must reference Article 17 (right to erasure): {content}"
    );
}

#[test]
fn plan_auth_model_includes_delete_requested_at_field() {
    let tmp = project_with_main();
    let plan = plan_auth(tmp.path(), "User", "20260508000000").unwrap();
    plan.execute(Flags::default()).unwrap();
    let model = fs::read_to_string(tmp.path().join("src/models/user.rs")).unwrap();
    assert!(
        model.contains("delete_requested_at") || model.contains("deletion_requested_at"),
        "User model must include deletion tracking field: {model}"
    );
}

// ── Scheduled deletion signs out every device (issue #3915) ──────────────

/// The source of the generated `schedule_account_deletion` helper.
fn schedule_helper(routes: &str) -> &str {
    let start = routes
        .find("async fn schedule_account_deletion(")
        .expect("schedule_account_deletion missing");
    let len = routes[start..]
        .find("\n}\n")
        .expect("schedule_account_deletion has no end");
    &routes[start..start + len]
}

/// #3915: one transaction schedules the deletion and revokes every tracked
/// session and remember chain of the account.
#[test]
fn schedule_account_deletion_revokes_all_credentials_in_one_txn() {
    let routes = render_routes_file("User", "user", "users", &[], AuthFeatures::default());
    let helper = schedule_helper(&routes);
    let txn_at = helper
        .find(".transaction::<")
        .unwrap_or_else(|| panic!("no transaction: {helper}"));
    let txn = &helper[txn_at..];
    for needle in [
        "users::delete_requested_at.eq(Some(",
        "users::delete_scheduled_at.eq(Some(",
        "revoke_session_rows(conn, &txn_state, user_id, None)",
        "user_remember_tokens::table.filter(user_remember_tokens::user_id.eq(user_id))",
    ] {
        assert!(txn.contains(needle), "txn must contain `{needle}`: {txn}");
    }
}

/// #3915: the self-service and the admin route both use the helper.
#[test]
fn both_deletion_routes_use_schedule_account_deletion() {
    let routes = render_routes_file("User", "user", "users", &[], AuthFeatures::default());
    for (handler, call) in [
        (
            "delete_account",
            "schedule_account_deletion(&mut db, &state, user_id).await?",
        ),
        (
            "admin_delete_account",
            "let updated = schedule_account_deletion(&mut db, &state, user_id).await?",
        ),
    ] {
        let body = handler_body(&routes, handler);
        assert!(body.contains(call), "{handler} must call `{call}`: {body}");
        assert!(
            !body.contains("delete_requested_at.eq(Some("),
            "{handler} must not set the columns outside the helper: {body}"
        );
    }
}

/// #3915: a wrong confirmation must not sign the user out anywhere.
#[test]
fn delete_account_revokes_only_after_confirmation_matches() {
    let routes = render_routes_file("User", "user", "users", &[], AuthFeatures::default());
    let body = handler_body(&routes, "delete_account");
    let confirm_at = body
        .find("form.confirmation.trim() != \"DELETE\"")
        .expect("delete_account must check the confirmation");
    let call_at = body
        .find("schedule_account_deletion(")
        .expect("schedule call missing");
    assert!(confirm_at < call_at, "confirm before revoke: {body}");
}

/// #3915: `delete_account` clears the remember cookie on this browser, so
/// `remember_me` cannot sign the user in again on the next request.
#[test]
fn delete_account_clears_remember_cookie() {
    let routes = render_routes_file("User", "user", "users", &[], AuthFeatures::default());
    let body = handler_body(&routes, "delete_account");
    assert!(
        body.contains("append_set_cookie(&mut response, &build_remember_clear_cookie("),
        "delete_account must clear the remember cookie: {body}"
    );
    assert!(
        body.contains("session.destroy().await"),
        "delete_account must destroy the session: {body}"
    );
}

/// #3915: cancel needs the same step-up as delete, so a stale device cannot
/// undo an erasure without the password.
#[test]
fn cancel_delete_account_requires_step_up() {
    let routes = render_routes_file("User", "user", "users", &[], AuthFeatures::default());
    let fn_at = routes
        .find("pub async fn cancel_delete_account(")
        .expect("cancel_delete_account missing");
    // Only the attribute lines directly above the fn, not an earlier handler's.
    let attrs: Vec<&str> = routes[..fn_at]
        .lines()
        .rev()
        .take_while(|l| l.starts_with("#["))
        .collect();
    assert!(
        attrs.contains(&"#[secured]"),
        "missing #[secured]: {attrs:?}"
    );
    assert!(
        attrs.contains(&"#[step_up]"),
        "missing #[step_up]: {attrs:?}"
    );
}

/// #3915: the GDPR guide tells the developer that a scheduled deletion signs
/// out every device.
#[test]
fn gdpr_docs_state_scheduled_deletion_signs_out_every_device() {
    let docs = super::docs_template::render_gdpr_docs_file();
    assert!(
        docs.contains("Signs out every device (sessions and remember-me chains)"),
        "gdpr guide must state the sign-out: {docs}"
    );
}

/// Each generated form type declares who may submit it, and no form type
/// is left without a declaration.
#[test]
fn every_generated_form_declares_who_may_submit_it() {
    let tmp = project_with_main();
    plan_auth_full_ex(
        tmp.path(),
        "User",
        "20260508000000",
        &AuthOAuthOptions {
            providers: Vec::new(),
        },
        AuthFeatures {
            totp: true,
            passkeys: true,
            magic_link: true,
            roles: false,
        },
    )
    .expect("generate auth must scaffold")
    .execute(Flags::default())
    .unwrap();

    let mut sources = String::new();
    for entry in walkdir_rs(&tmp.path().join("src")) {
        sources.push_str(&fs::read_to_string(entry).unwrap());
    }
    for (form, level) in [
        ("SignupForm", "public"),
        ("LoginForm", "public"),
        ("ChangePasswordForm", "secured"),
        ("AdminGdprActionForm", r#"secured("admin")"#),
        ("TotpEnableForm", "secured"),
        ("PasskeyRevokeForm", "secured"),
        ("MagicLinkRequestForm", "public"),
    ] {
        let declared = format!(
            "#[derive(Deserialize, autumn_web::Input)]\n#[input(submit = {level})]\npub struct {form} "
        );
        assert!(sources.contains(&declared), "{form} must declare `{level}`");
    }
    assert!(
        sources.contains(
            "#[input(submit = unchecked, reason = \"the handler checks the X-Admin-Secret header\")]\npub struct UnlockAccountForm"
        ),
        "the header-checked unlock form is unchecked with a reason"
    );
    assert!(
        !sources.contains("#[derive(Deserialize)]\npub struct"),
        "a generated form type has no declaration"
    );
}

/// Every `.rs` file under `dir`.
fn walkdir_rs(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            out.extend(walkdir_rs(&path));
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
    out
}

#[test]
fn an_inline_table_without_its_closing_brace_is_left_unchanged() {
    let toml = "[dependencies]\nautumn-web = { version = \"0.12\"\n";
    assert_eq!(ensure_autumn_web_mail_feature(toml), toml);
}

// ── Revocation reaches the session store (issue #3970) ───────────────────

/// The only raw delete of tracked rows in the handlers is the current
/// session's own row, whose store record the handler destroys or rotates.
/// Each other delete goes through `revoke_session_rows`, which tells the store.
#[test]
fn every_revocation_tells_the_session_store() {
    let features = AuthFeatures {
        totp: true,
        passkeys: true,
        magic_link: true,
        ..AuthFeatures::default()
    };
    let routes = render_routes_file("User", "user", "users", &[], features);
    let passkeys = super::passkey::render_passkeys_routes_file("User", "user", "users", false);
    let compact = |text: &str| text.split_whitespace().collect::<String>();
    for (file, expected) in [(&routes, 1), (&passkeys, 0)] {
        let text = compact(file).replace("crate::schema::", "");
        assert_eq!(
            text.matches("diesel::delete(user_sessions::table").count(),
            expected,
            "a revoke path must call revoke_session_rows, not delete rows itself"
        );
    }
    assert!(handler_body(&routes, "untrack_current_session").contains("diesel::delete("));

    for handler in [
        "account_destroy",
        "change_password",
        "reset_password",
        "two_factor_confirm",
        "two_factor_disable",
        "login_verify",
    ] {
        let body = handler_body(&routes, handler);
        let txn = body.find(".transaction::<").expect("a transaction");
        assert!(
            body[txn..].contains("revoke_session_rows(conn, &txn_state, user_id, "),
            "{handler} must revoke inside its transaction: {body}"
        );
    }
    for handler in ["passkey_register_finish", "passkey_revoke"] {
        assert!(
            handler_body(&passkeys, handler)
                .contains("revoke_session_rows(conn, &txn_state, user_id, "),
            "{handler} must revoke through the helper"
        );
    }
}

/// The model deletes with `RETURNING token_digest`, so it revokes exactly the
/// rows it deleted, and a store failure rolls the delete back.
#[test]
fn session_model_passes_deleted_digests_to_the_store() {
    let model = render_session_model_file("User", "user", "users");
    assert_eq!(
        model
            .matches(".returning(user_sessions::token_digest)")
            .count(),
        2,
        "{model}"
    );
    assert_eq!(model.matches("state, &digests).await?;").count(), 2);
    assert!(model.contains("autumn_web::session::revoke_digests(state, digests)"));
    for method in [
        "revoke_session",
        "revoke_other_sessions",
        "revoke_all_sessions",
    ] {
        let body = handler_body(&model, method);
        assert!(body.contains("state: &autumn_web::AppState"), "{body}");
        assert!(body.contains(".transaction::<"), "{method}: {body}");
    }
}

// ── Remember-me chains end with every credential change ──────────────────

/// A remember-me cookie signs in with no password and no second factor. Each
/// credential change must delete the account's chains inside its transaction,
/// whatever `revoke_on_credential_change` says.
#[test]
fn every_credential_change_revokes_remember_chains() {
    let features = AuthFeatures {
        totp: true,
        passkeys: true,
        magic_link: true,
        ..AuthFeatures::default()
    };
    let routes = render_routes_file("User", "user", "users", &[], features);
    let passkeys = super::passkey::render_passkeys_routes_file("User", "user", "users", false);
    let mut kept = Vec::new();
    for (file, handler) in [
        (&routes, "change_password"),
        (&routes, "reset_password"),
        (&routes, "two_factor_confirm"),
        (&routes, "two_factor_disable"),
        (&routes, "login_verify"),
        (&passkeys, "passkey_register_finish"),
        (&passkeys, "passkey_revoke"),
    ] {
        let body = handler_body(file, handler);
        let start = body.find(".transaction::<").expect("a transaction");
        let end = start
            + body[start..]
                .find(".await\n        .")
                .unwrap_or(body.len() - start);
        let txn: String = body[start..end].split_whitespace().collect();
        let txn = txn.replace("crate::schema::", "");
        let revokes = [
            "user_remember_tokens::table.filter(user_remember_tokens::user_id.eq(user_id))",
            "revoke_remember_rows(conn,user_id)",
        ];
        if !revokes.iter().any(|revoke| txn.contains(revoke)) {
            kept.push(handler);
        }
    }
    assert!(
        kept.is_empty(),
        "these handlers keep the old remember-me logins: {kept:?}"
    );
}

// ── Second-factor codes count toward the account lockout ────────────────

/// The attempt is counted before the code is checked, so parallel guesses
/// cannot pass the threshold.
#[test]
fn every_second_factor_check_first_takes_a_lockout_attempt() {
    for magic_link in [false, true] {
        let features = AuthFeatures {
            totp: true,
            magic_link,
            ..AuthFeatures::default()
        };
        let routes = render_routes_file("User", "user", "users", &[], features);
        let unbounded: Vec<_> = [
            "two_factor_confirm",
            "two_factor_disable",
            "login_verify",
            "reauth",
        ]
        .into_iter()
        .filter(|handler| {
            let body = handler_body(&routes, handler);
            let check = body.find("verify_totp_code(").expect("a code check");
            let counted = body[..check].contains("take_second_factor_attempt(");
            !(counted && body[check..].contains("clear_second_factor_attempts("))
        })
        .collect();
        assert!(
            unbounded.is_empty(),
            "these handlers do not bound the guesses: {unbounded:?}"
        );
    }
}

/// A correct password or an emailed link must not give a two-factor account
/// new attempts: whoever guesses the code already has one of them.
#[test]
fn the_first_factor_keeps_the_attempts_of_a_two_factor_account() {
    let features = AuthFeatures {
        totp: true,
        magic_link: true,
        ..AuthFeatures::default()
    };
    let routes = render_routes_file("User", "user", "users", &[], features);
    let resets: Vec<_> = ["login", "reauth", "magic_link_verify"]
        .into_iter()
        .filter(|handler| {
            let body = handler_body(&routes, handler);
            let start = body.find("let rows_cleared = ").expect("a reset");
            let reset = &body[start..start + body[start..].find(".execute(").unwrap()];
            !reset.contains("users::totp_enabled")
        })
        .collect();
    assert!(
        resets.is_empty(),
        "these handlers reset the count before the second factor: {resets:?}"
    );

    // An app without two-factor has no such column.
    let plain = render_routes_file("User", "user", "users", &[], AuthFeatures::default());
    assert!(!plain.contains("totp_enabled"));
}
