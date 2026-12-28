//! `autumn generate wizard` — scaffold a multi-step form wizard.
//!
//! # Usage
//!
//! ```text
//!   autumn generate wizard <name> <step1> <step2> ...
//! ```
//!
//! # Example
//!
//!   autumn generate wizard checkout shipping payment review
//!
//! Emits:
//!  - `src/wizards/<name>.rs`     — step structs, GET + POST handlers, progress rendering
//!  - `src/wizards/mod.rs`        — created or updated with `pub mod <name>`
//!  - `tests/<name>_wizard.rs`    — integration test (step 1 → invalid 2 → valid 2 → commit)

use std::path::Path;

use super::emit::Plan;
use super::model::ensure_cargo_dependencies;
use super::naming::{humanize_label, pascal, snake};
use super::scaffold::has_shared_layout;
use super::schema_edit::add_mod_declaration;
use super::{GenerateError, ensure_project_root, read_or_empty};

/// Minimum two steps are required.
const MIN_STEPS: usize = 2;

/// Step names reserved for internal wizard handlers.
const RESERVED_STEP_NAMES: &[&str] = &["confirm", "commit", "cancel"];

/// Crates the generated step structs name directly: `serde` for the
/// `Serialize`/`Deserialize` import and derives, `validator` because
/// `#[derive(Validate)]` expands to `::validator::…` paths. The `autumn new`
/// template ships neither (#4024).
const WIZARD_DEPS: &[(&str, &str)] = &[
    ("serde", "{ version = \"1\", features = [\"derive\"] }"),
    (
        "validator",
        "{ version = \"0.21\", features = [\"derive\"] }",
    ),
];

/// Compute the file actions for `autumn generate wizard`.
///
/// `name` is the wizard name (e.g. `checkout`).
/// `steps` is an ordered list of step names (e.g. `["shipping", "payment", "review"]`).
///
/// # Errors
///
/// Returns [`GenerateError::InvalidName`] when the wizard name or any step
/// name fails Rust identifier validation.  Returns [`GenerateError::Config`]
/// when fewer than two steps are provided.  Returns
/// [`GenerateError::NotInProject`] when the working directory is not an Autumn
/// project root.
pub fn plan_wizard(
    project_root: &Path,
    name: &str,
    steps: &[String],
) -> Result<Plan, GenerateError> {
    ensure_project_root(project_root)?;
    validate_wizard_name(name)?;
    for step in steps {
        validate_wizard_name(step)?;
    }
    if steps.len() < MIN_STEPS {
        return Err(GenerateError::Config(format!(
            "wizard requires at least {MIN_STEPS} steps; got {}",
            steps.len()
        )));
    }

    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    for step in steps {
        let normalized = snake(step);
        if RESERVED_STEP_NAMES.contains(&normalized.as_str()) {
            return Err(GenerateError::Config(format!(
                "step name '{normalized}' is reserved by the wizard generator"
            )));
        }
        if !seen.insert(normalized.clone()) {
            return Err(GenerateError::Config(format!(
                "duplicate step name after normalization: '{normalized}'"
            )));
        }
    }

    let snake_name = snake(name);
    let pascal_name = pascal(name);
    let shared_layout =
        has_shared_layout(&read_or_empty(&project_root.join("src").join("main.rs")));

    let mut plan = Plan::new(project_root);

    let wizards_dir = project_root.join("src").join("wizards");

    plan.create(
        wizards_dir.join(format!("{snake_name}.rs")),
        render_wizard_file(&snake_name, &pascal_name, steps, shared_layout),
    );

    let mod_file = wizards_dir.join("mod.rs");
    let updated_mod = add_mod_declaration(&read_or_empty(&mod_file), &snake_name);
    plan.modify(mod_file.clone(), updated_mod);
    plan.push_revert(crate::generate::emit::Revert::ModDecl {
        path: mod_file,
        name: snake_name.clone(),
    });

    plan.create(
        project_root
            .join("tests")
            .join(format!("{snake_name}_wizard.rs")),
        render_wizard_test(&snake_name, &pascal_name, steps),
    );

    let cargo_path = project_root.join("Cargo.toml");
    let cargo_existing = read_or_empty(&cargo_path);
    let updated_cargo = ensure_cargo_dependencies(&cargo_existing, WIZARD_DEPS);
    if updated_cargo != cargo_existing {
        plan.modify(cargo_path.clone(), updated_cargo);
    }
    // Pushed unconditionally: destroy recomputes this plan against the
    // generated Cargo.toml, where these entries are already present. The
    // deps stay while another wizard file remains in `src/wizards/`.
    let dep_names: Vec<String> = WIZARD_DEPS
        .iter()
        .map(|(name, _)| *name)
        .filter(|name| !super::model::TEMPLATE_SHIPPED_CARGO_DEPS.contains(name))
        .map(str::to_owned)
        .collect();
    if !dep_names.is_empty() {
        plan.push_revert(crate::generate::emit::Revert::CargoDeps {
            path: cargo_path,
            names: dep_names,
            owner_dir: wizards_dir,
        });
    }

    Ok(plan)
}

fn validate_wizard_name(name: &str) -> Result<(), GenerateError> {
    let Some(first) = name.chars().next() else {
        return Err(GenerateError::InvalidName(
            name.to_owned(),
            "name cannot be empty".into(),
        ));
    };
    if !first.is_ascii_alphabetic() && first != '_' {
        return Err(GenerateError::InvalidName(
            name.to_owned(),
            "name must start with an ASCII letter or underscore".into(),
        ));
    }
    if !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return Err(GenerateError::InvalidName(
            name.to_owned(),
            "only ASCII letters, digits, and underscores are allowed".into(),
        ));
    }
    if name.chars().all(|c| c == '_') {
        return Err(GenerateError::InvalidName(
            name.to_owned(),
            "name must contain at least one letter or digit".into(),
        ));
    }
    let normalized = snake(name);
    if super::dsl::is_rust_keyword(&normalized) {
        return Err(GenerateError::InvalidName(
            name.to_owned(),
            format!("'{normalized}' is a Rust keyword and cannot be used as a module name"),
        ));
    }
    Ok(())
}

fn render_wizard_file(
    snake_name: &str,
    pascal_name: &str,
    steps: &[String],
    shared_layout: bool,
) -> String {
    let step_structs = render_step_structs(steps);
    let handlers = render_step_handlers(snake_name, pascal_name, steps);
    let page_fn = render_page_fn(snake_name, shared_layout);

    format!(
        r#"//! `{pascal_name}` wizard — generated by `autumn generate wizard`.
//!
//! Registers routes for each step, the commit handler, and a cancel handler.
//! Mount them in `src/main.rs`:
//!
//! ```rust,ignore
//! .routes(routes![
{route_list}
//! ])
//! ```

use autumn_web::prelude::*;
use autumn_web::form::ChangesetForm;
use autumn_web::widgets::{{ConfirmActionConfig, confirm_action}};
use autumn_web::wizard::{{WizardContext, wizard_progress}};
use serde::{{Deserialize, Serialize}};

// ── Wizard configuration ───────────────────────────────────────────

/// The name that namespaces this wizard's session keys.
pub const WIZARD_NAME: &str = "{snake_name}";

/// The ordered list of step names.
pub const STEPS: &[&str] = &[{step_list_str}];

/// Helper: build a [`WizardContext`] for this wizard from the given session.
pub fn wizard_context(session: Session) -> WizardContext {{
    WizardContext::new(session, WIZARD_NAME, STEPS.iter().map(|s| s.to_string()))
}}

{page_fn}

{exits_fn}

// ── Step structs ───────────────────────────────────────────────────

{step_structs}

// ── Route handlers ────────────────────────────────────────────────

{handlers}
"#,
        pascal_name = pascal_name,
        snake_name = snake_name,
        route_list = render_route_list_comment(snake_name, steps),
        step_list_str = steps
            .iter()
            .map(|s| format!("\"{}\"", snake(s)))
            .collect::<Vec<_>>()
            .join(", "),
        step_structs = step_structs,
        handlers = handlers,
        page_fn = page_fn,
        exits_fn = render_exits_fn(snake_name),
    )
}

/// The `wizard_page` helper every generated handler renders through.
///
/// A step page is a whole document: it needs a `<title>`, `lang`, an `<h1>`
/// and a `<main>` landmark, and the widgets stylesheet that styles the
/// progress indicator. When `src/main.rs` has the shared 4-arg `layout` that
/// `autumn new` writes, the page goes through it, so the wizard gets the
/// app's nav, skip link and footer like every scaffold page. Otherwise the
/// file carries a minimal document of its own.
fn render_page_fn(snake_name: &str, shared_layout: bool) -> String {
    let heading = humanize_label(snake_name);
    let doc = format!(
        r#"// ── Page layout ────────────────────────────────────────────────────

/// The heading every page of this wizard shows.
const WIZARD_TITLE: &str = "{heading}";

/// Render one page of the wizard as a complete document.
///
/// `title` names the step, so each step has its own browser tab title.
/// `path` is the page's own URL."#
    );
    if shared_layout {
        format!(
            r#"{doc} The app's shared `layout` uses it to mark the
/// current nav link.
fn wizard_page(title: &str, path: &str, content: Markup) -> Markup {{
    let content = html! {{
        h1 {{ (WIZARD_TITLE) }}
        (content)
    }};
    crate::layout(&format!("{{title}} - {{WIZARD_TITLE}}"), path, html! {{}}, content)
}}"#
        )
    } else {
        format!(
            r#"{doc} Replace this with your app's layout when it has one.
fn wizard_page(title: &str, _path: &str, content: Markup) -> Markup {{
    html! {{
        (autumn_web::PreEscaped("<!DOCTYPE html>"))
        html lang="en" {{
            head {{
                meta charset="utf-8";
                meta name="viewport" content="width=device-width, initial-scale=1";
                title {{ (title) " - " (WIZARD_TITLE) }}
                link rel="stylesheet" href=(autumn_web::ui::WIDGETS_CSS_PATH);
                // Opens the Cancel dialog in browsers without the `command` attribute.
                script src=(autumn_web::htmx::AUTUMN_WIDGETS_JS_PATH) defer {{}}
            }}
            body {{
                main {{
                    h1 {{ (WIZARD_TITLE) }}
                    (content)
                }}
            }}
        }}
    }}
}}"#
        )
    }
}

/// The `wizard_exits` helper every generated page shows under its form.
///
/// Without it the `cancel` route has no control that posts to it, and a user
/// who sees a mistake on the review page has no link to the step that holds
/// it. Cancel throws the answers away, so it asks first. It uses
/// `confirm_action` because the default CSP blocks an inline `onclick`.
fn render_exits_fn(snake_name: &str) -> String {
    format!(
        r#"/// The ways out of a page: a link to the previous step, and Cancel.
///
/// `back` is the URL and the name of the previous step; the first step has
/// none. Saved answers stay when the user goes back. Cancel asks first, then
/// posts to `cancel`, which clears them.
fn wizard_exits(back: Option<(&str, &str)>, csrf_field: &str, csrf_token: &str) -> Markup {{
    let config = ConfirmActionConfig::new()
        .title("Discard your answers?")
        .confirm_label("Discard answers")
        .cancel_label("Keep going")
        .trigger_class("autumn-button autumn-button--link")
        .csrf_field(csrf_field);
    html! {{
        @if let Some((href, step)) = back {{
            p {{ a class="autumn-button autumn-button--link" href=(href) {{ "Back to " (step) }} }}
        }}
        (confirm_action("cancel-wizard", "Cancel", "/{snake_name}/cancel", "POST", csrf_token, &config))
    }}
}}"#
    )
}

/// The `back` argument of `wizard_exits` for a page that follows `previous`.
fn render_back_arg(snake_name: &str, previous: Option<&str>) -> String {
    previous.map_or_else(
        || "None".to_owned(),
        |step| {
            let label = humanize_label(step);
            format!("Some((\"/{snake_name}/{step}\", \"{label}\"))")
        },
    )
}

fn render_route_list_comment(snake_name: &str, steps: &[String]) -> String {
    let mut lines = Vec::new();
    for step in steps {
        let s = snake(step);
        lines.push(format!("//!     {snake_name}::show_{s},"));
        lines.push(format!("//!     {snake_name}::submit_{s},"));
    }
    lines.push(format!("//!     {snake_name}::show_confirm,"));
    lines.push(format!("//!     {snake_name}::commit,"));
    lines.push(format!("//!     {snake_name}::cancel,"));
    lines.join("\n")
}

fn render_step_structs(steps: &[String]) -> String {
    steps
        .iter()
        .map(|step| {
            let pascal_step = pascal(step);
            let snake_step = snake(step);
            format!(
                r"/// Form data for the `{snake_step}` step.
///
/// Add `#[validate(...)]` rules to enforce per-step constraints.
#[derive(Debug, Default, Clone, Serialize, Deserialize, Validate)]
pub struct {pascal_step}Form {{
    // TODO: add fields for the {snake_step} step, e.g.:
    // pub field_name: String,
}}
"
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn render_single_step_handler(
    s: &str,
    pascal_step: &str,
    snake_name: &str,
    base_path: &str,
    previous: Option<&str>,
    next_path: &str,
) -> String {
    let label = humanize_label(s);
    let back = render_back_arg(snake_name, previous);
    format!(
        r#"/// Show the `{s}` step form.
#[get("/{snake_name}/{s}")]
pub async fn show_{s}(
    session: Session,
    csrf: Option<CsrfToken>,
    csrf_field: Option<CsrfFormField>,
) -> impl IntoResponse {{
    let wizard = wizard_context(session.clone());
    if let Err(redirect_url) = wizard.guard_step("{s}", "{base_path}").await {{
        return Redirect::to(&redirect_url).into_response();
    }}
    let data: {pascal_step}Form = wizard.step_data("{s}").await.unwrap_or_default();
    let csrf_field = csrf_field.as_ref().map_or("_csrf", |f| f.0.as_str());
    let csrf_token = csrf.as_ref().map_or("", |t| t.token());
    let form = ChangesetForm::blank(data, csrf_token).with_csrf_field(csrf_field);
    wizard_page("{label}", "/{snake_name}/{s}", html! {{
        (wizard_progress(&wizard, "{s}").await)
        (form.form_tag("/{snake_name}/{s}", "post", html! {{
            // TODO: render form fields, e.g.:
            // (form.text_input("field_name", "Field Label"))
            (form.submit_button("Continue"))
        }}))
        (wizard_exits({back}, csrf_field, csrf_token))
    }})
    .into_response()
}}

/// Handle `{s}` step submission.
#[post("/{snake_name}/{s}")]
pub async fn submit_{s}(
    session: Session,
    csrf_field: Option<CsrfFormField>,
    form: ChangesetForm<{pascal_step}Form>,
) -> impl IntoResponse {{
    let wizard = wizard_context(session.clone());
    if let Err(redirect_url) = wizard.guard_step("{s}", "{base_path}").await {{
        return Redirect::to(&redirect_url).into_response();
    }}
    match form.into_valid() {{
        Ok(data) => {{
            if wizard.save_step("{s}", &data).await.is_err() {{
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            }}
            Redirect::to("{next_path}").into_response()
        }}
        Err(form) => {{
            let csrf_field = csrf_field.as_ref().map_or("_csrf", |f| f.0.as_str());
            let csrf_token = form.csrf_token().unwrap_or_default();
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                wizard_page("{label}", "/{snake_name}/{s}", html! {{
                    (wizard_progress(&wizard, "{s}").await)
                    (form.form_tag("/{snake_name}/{s}", "post", html! {{
                        // TODO: render form fields
                        (form.submit_button("Continue"))
                    }}))
                    (wizard_exits({back}, csrf_field, csrf_token))
                }}),
            )
                .into_response()
        }}
    }}
}}
"#
    )
}

fn render_step_handlers(snake_name: &str, _pascal_name: &str, steps: &[String]) -> String {
    let mut out = Vec::new();
    let base_path = format!("/{snake_name}");

    let mut previous: Option<String> = None;
    for (i, step) in steps.iter().enumerate() {
        let s = snake(step);
        let pascal_step = pascal(step);
        let next_path = if i + 1 < steps.len() {
            format!("{}/{}", base_path, snake(&steps[i + 1]))
        } else {
            format!("{base_path}/confirm")
        };
        out.push(render_single_step_handler(
            &s,
            &pascal_step,
            snake_name,
            &base_path,
            previous.as_deref(),
            &next_path,
        ));
        previous = Some(s);
    }
    let confirm_back = render_back_arg(snake_name, previous.as_deref());

    // Confirm (GET) + Commit (POST) + Cancel handlers
    let load_steps = steps
        .iter()
        .map(|step| {
            let s = snake(step);
            let pascal_step = pascal(step);
            format!(
                "    let {s}_data: Option<{pascal_step}Form> = wizard.step_data(\"{s}\").await;"
            )
        })
        .collect::<Vec<_>>()
        .join("\n");

    out.push(format!(
        r#"/// Show a summary of all wizard steps for the user to review before committing.
#[get("/{snake_name}/confirm")]
pub async fn show_confirm(
    session: Session,
    csrf: Option<CsrfToken>,
    csrf_field: Option<CsrfFormField>,
) -> impl IntoResponse {{
    let wizard = wizard_context(session.clone());

    // Guard: redirect to the first incomplete step if not all steps are done.
    if let Some(incomplete) = wizard.first_incomplete_step().await {{
        return Redirect::to(&format!("{base_path}/{{incomplete}}")).into_response();
    }}

{load_steps}
    let csrf_field_name = csrf_field.as_ref().map_or("_csrf", |f| f.0.as_str());
    let csrf_token_value = csrf.as_ref().map_or("", |t| t.token());
    wizard_page("Confirm", "/{snake_name}/confirm", html! {{
        (wizard_progress(&wizard, "confirm").await)
        // TODO: render a summary of all step data for the user to review.
        form action="/{snake_name}/commit" method="post" {{
            input type="hidden" name=(csrf_field_name) value=(csrf_token_value) {{}}
            button type="submit" {{ "Confirm and Submit" }}
        }}
        (wizard_exits({confirm_back}, csrf_field_name, csrf_token_value))
    }})
    .into_response()
}}

/// Commit the wizard — POST only to prevent CSRF attacks.
///
/// Assembles all step data, performs the final action, then clears the wizard state.
#[post("/{snake_name}/commit")]
pub async fn commit(session: Session) -> impl IntoResponse {{
    let wizard = wizard_context(session.clone());

    // Guard: if any step is incomplete, redirect to the first incomplete step.
    if let Some(incomplete) = wizard.first_incomplete_step().await {{
        return Redirect::to(&format!("{base_path}/{{incomplete}}")).into_response();
    }}

    // Load all step data.
{load_steps}
    // TODO: use the step data to create the record, e.g.:
    // let new_item = NewItem {{ field: step1_data.field, ... }};
    // repo.create(new_item).await?;

    // Clear wizard state from the session.
    wizard.clear().await;
    // TODO: add a flash success message and redirect to a confirmation page.
    Redirect::to("/").into_response()
}}

/// Cancel the wizard — POST only to prevent accidental state loss.
///
/// Clears all wizard session data and redirects away.
#[post("/{snake_name}/cancel")]
pub async fn cancel(session: Session) -> impl IntoResponse {{
    let wizard = wizard_context(session.clone());
    wizard.clear().await;
    // TODO: add a flash message and redirect appropriately.
    Redirect::to("/").into_response()
}}
"#
    ));

    out.join("\n")
}

fn render_wizard_test(snake_name: &str, _pascal_name: &str, steps: &[String]) -> String {
    let first_step = snake(&steps[0]);
    let second_step = if steps.len() > 1 {
        snake(&steps[1])
    } else {
        first_step.clone()
    };

    format!(
        r#"//! Integration test for the `{snake_name}` wizard — generated by `autumn generate wizard`.
//!
//! Tests:
//!   1. GET step 1 renders the form with progress indicator.
//!   2. POST step 1 with invalid data returns 422 and preserved errors.
//!   3. POST step 1 with valid data advances to step 2.
//!   4. GET step 2 with step 1 incomplete redirects to step 1 (guard).
//!   5. POST step 2 with valid data advances and commits.

use autumn_web::prelude::*;
use autumn_web::test::TestApp;

// Import the wizard module from the application's source.
// Adjust the path based on where you wired it up in `src/main.rs`.
// use crate::wizards::{snake_name};

#[tokio::test]
#[ignore = "update route registration and step struct fields before running"]
async fn {snake_name}_wizard_happy_path() {{
    // Build a test app with the wizard routes mounted.
    // let client = TestApp::new()
    //     .routes(routes![
    //         {snake_name}::show_{first_step},
    //         {snake_name}::submit_{first_step},
    //         {snake_name}::show_{second_step},
    //         {snake_name}::submit_{second_step},
    //         {snake_name}::show_confirm,
    //         {snake_name}::commit,
    //         {snake_name}::cancel,
    //     ])
    //     .build();

    // // Step 1: GET renders progress indicator
    // client.get("/{snake_name}/{first_step}").send().await
    //     .assert_ok()
    //     .assert_selector(".autumn-wizard-progress")
    //     .assert_selector("li[aria-current='step']");

    // // Step 1: POST valid data → redirect to step 2
    // client.post("/{snake_name}/{first_step}")
    //     .form("field_name=value")
    //     .send().await
    //     .assert_status(302);

    // // Step 2: guard blocks jump if step 1 missing (fresh session)
    // let client2 = TestApp::new()
    //     .routes(routes![
    //         {snake_name}::show_{second_step},
    //     ])
    //     .build();
    // client2.get("/{snake_name}/{second_step}").send().await
    //     .assert_status(302);

    todo!("fill in step fields and form values, then remove #[ignore]");
}}

#[tokio::test]
#[ignore = "update route registration and step struct fields before running"]
async fn {snake_name}_step2_invalid_rerender_with_errors() {{
    // let client = TestApp::new()
    //     .routes(routes![...])
    //     .build();
    //
    // // POST invalid data to step 2 → 422 with error markup
    // client.post("/{snake_name}/{second_step}")
    //     .form("") // missing required fields
    //     .send().await
    //     .assert_status(422)
    //     .assert_selector(".autumn-wizard-progress"); // progress still shown

    todo!("fill in step fields and form values, then remove #[ignore]");
}}

#[tokio::test]
#[ignore = "update route registration and step struct fields before running"]
async fn {snake_name}_cancel_clears_session_state() {{
    // let client = TestApp::new()
    //     .routes(routes![
    //         {snake_name}::show_{first_step},
    //         {snake_name}::submit_{first_step},
    //         {snake_name}::cancel,
    //     ])
    //     .build();
    //
    // // Save step 1 then cancel
    // client.post("/{snake_name}/{first_step}").form("...").send().await;
    // client.post("/{snake_name}/cancel").send().await.assert_status(302);
    //
    // // After cancel, step 1 guard should redirect back to step 1
    // client.get("/{snake_name}/{second_step}").send().await
    //     .assert_status(302);

    todo!("fill in step fields and form values, then remove #[ignore]");
}}
"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::generate::Flags;
    use std::fs;
    use tempfile::TempDir;

    fn project() -> TempDir {
        let tmp = TempDir::new().unwrap();
        fs::write(tmp.path().join("Cargo.toml"), "[package]\nname=\"x\"\n").unwrap();
        tmp
    }

    fn steps3() -> Vec<String> {
        vec!["shipping".into(), "payment".into(), "review".into()]
    }

    // ── plan structure ─────────────────────────────────────────────

    #[test]
    fn plan_creates_wizard_file() {
        let tmp = project();
        let plan = plan_wizard(tmp.path(), "checkout", &steps3()).unwrap();
        assert!(
            plan.actions
                .iter()
                .any(|a| a.path().ends_with("src/wizards/checkout.rs")),
            "should create src/wizards/checkout.rs"
        );
    }

    #[test]
    fn plan_creates_or_updates_mod_file() {
        let tmp = project();
        let plan = plan_wizard(tmp.path(), "checkout", &steps3()).unwrap();
        assert!(
            plan.actions
                .iter()
                .any(|a| a.path().ends_with("src/wizards/mod.rs")),
            "should create/update src/wizards/mod.rs"
        );
    }

    #[test]
    fn plan_creates_integration_test() {
        let tmp = project();
        let plan = plan_wizard(tmp.path(), "checkout", &steps3()).unwrap();
        assert!(
            plan.actions
                .iter()
                .any(|a| a.path().ends_with("tests/checkout_wizard.rs")),
            "should create tests/checkout_wizard.rs"
        );
    }

    // ── wizard file contents ────────────────────────────────────────

    /// The 4-arg shared layout `autumn new` writes into `src/main.rs`.
    const SHARED_LAYOUT_MAIN: &str = "pub fn layout(title: &str, current_path: &str, \
        flash: maud::Markup, content: maud::Markup) -> maud::Markup { content }\n";

    fn planned_wizard_file(plan: &Plan) -> String {
        plan.actions
            .iter()
            .find_map(|a| match a {
                crate::generate::emit::Action::Create { path, contents }
                    if path.ends_with("src/wizards/checkout.rs") =>
                {
                    Some(contents.clone())
                }
                _ => None,
            })
            .expect("plan creates src/wizards/checkout.rs")
    }

    /// Every page a handler returns goes through `wizard_page`, never a bare
    /// `html!` fragment: a fragment has no `<title>`, `lang`, `<h1>` or
    /// `<main>` (axe `document-title` and `html-has-lang`, both serious).
    fn assert_every_page_wrapped(content: &str) {
        for (title, path) in [
            ("Shipping", "/checkout/shipping"),
            ("Payment", "/checkout/payment"),
            ("Review", "/checkout/review"),
        ] {
            let call = format!("wizard_page(\"{title}\", \"{path}\", html! {{");
            assert_eq!(
                content.matches(&call).count(),
                2,
                "GET and 422 re-render of {path} must both render through wizard_page"
            );
        }
        assert!(content.contains("wizard_page(\"Confirm\", \"/checkout/confirm\", html! {"));
        assert!(
            !content.contains("    html! {\n        (wizard_progress"),
            "no handler may return a bare fragment"
        );
        assert!(content.contains("const WIZARD_TITLE: &str = \"Checkout\";"));
    }

    #[test]
    fn wizard_pages_render_through_the_apps_shared_layout() {
        let tmp = project();
        fs::create_dir_all(tmp.path().join("src")).unwrap();
        fs::write(tmp.path().join("src/main.rs"), SHARED_LAYOUT_MAIN).unwrap();
        let content = planned_wizard_file(&plan_wizard(tmp.path(), "checkout", &steps3()).unwrap());
        assert_every_page_wrapped(&content);
        assert!(content.contains(
            "crate::layout(&format!(\"{title} - {WIZARD_TITLE}\"), path, html! {}, content)"
        ));
        assert!(content.contains("h1 { (WIZARD_TITLE) }"));
        assert!(
            !content.contains("html lang="),
            "the shared layout owns the document"
        );
    }

    #[test]
    fn wizard_pages_carry_their_own_document_without_a_shared_layout() {
        let tmp = project();
        let content = planned_wizard_file(&plan_wizard(tmp.path(), "checkout", &steps3()).unwrap());
        assert_every_page_wrapped(&content);
        assert!(!content.contains("crate::layout("));
        for needle in [
            "html lang=\"en\"",
            "title { (title) \" - \" (WIZARD_TITLE) }",
            "meta name=\"viewport\"",
            "link rel=\"stylesheet\" href=(autumn_web::ui::WIDGETS_CSS_PATH);",
            "script src=(autumn_web::htmx::AUTUMN_WIDGETS_JS_PATH) defer {}",
            "main {",
            "h1 { (WIZARD_TITLE) }",
        ] {
            assert!(content.contains(needle), "fallback document lacks {needle}");
        }
    }

    /// Every page, the 422 re-render included, shows `wizard_exits`. The first
    /// step has no Back link; the others name the step before them.
    #[test]
    fn every_page_offers_cancel_and_a_link_to_the_previous_step() {
        for shared_layout in [true, false] {
            let content = render_wizard_file("checkout", "Checkout", &steps3(), shared_layout);
            for (back, pages) in [
                ("None", 2),
                (r#"Some(("/checkout/shipping", "Shipping"))"#, 2),
                (r#"Some(("/checkout/payment", "Payment"))"#, 2),
                (r#"Some(("/checkout/review", "Review"))"#, 1),
            ] {
                assert_eq!(
                    content
                        .matches(&format!("(wizard_exits({back}, csrf"))
                        .count(),
                    pages,
                    "pages whose previous step is {back}"
                );
            }
            assert_eq!(
                content.matches("wizard_page(\"").count(),
                content.matches("(wizard_exits(").count(),
                "a page without a way back or out"
            );
        }
    }

    /// Cancel discards the answers, so it asks first, and it carries the CSRF
    /// field the app configured.
    #[test]
    fn cancel_asks_first_and_posts_to_the_cancel_route() {
        let content = render_wizard_file("checkout", "Checkout", &steps3(), true);
        assert!(content.contains(
            r#"(confirm_action("cancel-wizard", "Cancel", "/checkout/cancel", "POST", csrf_token, &config))"#
        ));
        assert!(content.contains(".csrf_field(csrf_field)"));
        assert!(content.contains("#[post(\"/checkout/cancel\")]"));
    }

    #[test]
    fn back_link_humanizes_and_normalizes_the_step_name() {
        let steps = vec!["ShippingAddress".to_owned(), "payment".to_owned()];
        let content = render_wizard_file("checkout", "Checkout", &steps, true);
        assert!(
            content.contains(r#"Some(("/checkout/shipping_address", "Shipping Address"))"#),
            "{content}"
        );
    }

    #[test]
    fn wizard_heading_humanizes_a_snake_case_name() {
        let content = render_wizard_file("add_bookmark", "AddBookmark", &steps3(), false);
        assert!(content.contains("const WIZARD_TITLE: &str = \"Add Bookmark\";"));
    }

    #[test]
    fn wizard_file_contains_wizard_name_constant() {
        let content = render_wizard_file("checkout", "Checkout", &steps3(), true);
        assert!(content.contains("pub const WIZARD_NAME: &str = \"checkout\""));
    }

    #[test]
    fn wizard_file_contains_steps_constant() {
        let content = render_wizard_file("checkout", "Checkout", &steps3(), true);
        assert!(
            content.contains("pub const STEPS: &[&str] = &[\"shipping\", \"payment\", \"review\"]")
        );
    }

    #[test]
    fn wizard_file_has_step_structs_for_all_steps() {
        let content = render_wizard_file("checkout", "Checkout", &steps3(), true);
        assert!(content.contains("pub struct ShippingForm"));
        assert!(content.contains("pub struct PaymentForm"));
        assert!(content.contains("pub struct ReviewForm"));
    }

    #[test]
    fn wizard_file_has_show_and_submit_handlers_for_each_step() {
        let content = render_wizard_file("checkout", "Checkout", &steps3(), true);
        for step in &["shipping", "payment", "review"] {
            assert!(
                content.contains(&format!("pub async fn show_{step}")),
                "missing show_{step}"
            );
            assert!(
                content.contains(&format!("pub async fn submit_{step}")),
                "missing submit_{step}"
            );
        }
    }

    #[test]
    fn wizard_file_has_commit_and_cancel_handlers() {
        let content = render_wizard_file("checkout", "Checkout", &steps3(), true);
        assert!(content.contains("pub async fn commit("));
        assert!(content.contains("pub async fn cancel("));
    }

    #[test]
    fn wizard_file_cancel_uses_post_not_get() {
        let content = render_wizard_file("checkout", "Checkout", &steps3(), true);
        assert!(
            content.contains("#[post(\"/checkout/cancel\")]"),
            "cancel handler must use POST to prevent accidental state loss"
        );
        assert!(
            !content.contains("#[get(\"/checkout/cancel\")]"),
            "cancel handler must not use GET"
        );
    }

    #[test]
    fn wizard_file_commit_uses_post_not_get() {
        let content = render_wizard_file("checkout", "Checkout", &steps3(), true);
        assert!(
            content.contains("#[post(\"/checkout/commit\")]"),
            "commit handler must use POST to prevent CSRF"
        );
        assert!(
            !content.contains("#[get(\"/checkout/commit\")]"),
            "commit handler must not use GET"
        );
    }

    #[test]
    fn wizard_file_has_confirm_handler() {
        let content = render_wizard_file("checkout", "Checkout", &steps3(), true);
        assert!(content.contains("pub async fn show_confirm("));
        assert!(content.contains("#[get(\"/checkout/confirm\")]"));
    }

    #[test]
    fn wizard_file_uses_guard_step() {
        let content = render_wizard_file("checkout", "Checkout", &steps3(), true);
        assert!(content.contains("wizard.guard_step("));
    }

    #[test]
    fn wizard_file_uses_wizard_progress() {
        let content = render_wizard_file("checkout", "Checkout", &steps3(), true);
        assert!(content.contains("wizard_progress("));
    }

    #[test]
    fn wizard_file_uses_save_step() {
        let content = render_wizard_file("checkout", "Checkout", &steps3(), true);
        assert!(content.contains("wizard.save_step("));
    }

    #[test]
    fn wizard_file_uses_step_data_for_repopulation() {
        let content = render_wizard_file("checkout", "Checkout", &steps3(), true);
        assert!(content.contains("wizard.step_data("));
    }

    #[test]
    fn wizard_file_clears_on_commit() {
        let content = render_wizard_file("checkout", "Checkout", &steps3(), true);
        assert!(content.contains("wizard.clear().await"));
    }

    #[test]
    fn wizard_file_clears_on_cancel() {
        let content = render_wizard_file("checkout", "Checkout", &steps3(), true);
        let count = content.matches("wizard.clear().await").count();
        assert!(
            count >= 2,
            "expected clear() in both commit and cancel handlers"
        );
    }

    #[test]
    fn wizard_file_step_submit_returns_422_on_invalid() {
        let content = render_wizard_file("checkout", "Checkout", &steps3(), true);
        assert!(content.contains("UNPROCESSABLE_ENTITY"));
    }

    // ── test file contents ─────────────────────────────────────────

    #[test]
    fn test_file_has_happy_path_test() {
        let content = render_wizard_test("checkout", "Checkout", &steps3());
        assert!(content.contains("fn checkout_wizard_happy_path"));
    }

    #[test]
    fn test_file_has_invalid_step_test() {
        let content = render_wizard_test("checkout", "Checkout", &steps3());
        assert!(content.contains("fn checkout_step2_invalid_rerender_with_errors"));
    }

    #[test]
    fn test_file_has_cancel_test() {
        let content = render_wizard_test("checkout", "Checkout", &steps3());
        assert!(content.contains("fn checkout_cancel_clears_session_state"));
    }

    #[test]
    fn test_file_references_wizard_progress_selector() {
        let content = render_wizard_test("checkout", "Checkout", &steps3());
        assert!(content.contains(".autumn-wizard-progress"));
        assert!(!content.contains("\".wizard-progress"), "{content}");
    }

    // ── validation ──────────────────────────────────────────────────

    #[test]
    fn plan_requires_minimum_two_steps() {
        let tmp = project();
        let result = plan_wizard(tmp.path(), "checkout", &["only".into()]);
        assert!(
            matches!(result.unwrap_err(), GenerateError::Config(_)),
            "should error when fewer than 2 steps"
        );
    }

    #[test]
    fn plan_rejects_empty_wizard_name() {
        let tmp = project();
        let result = plan_wizard(tmp.path(), "", &steps3());
        assert!(matches!(
            result.unwrap_err(),
            GenerateError::InvalidName(_, _)
        ));
    }

    #[test]
    fn plan_rejects_empty_step_name() {
        let tmp = project();
        let result = plan_wizard(tmp.path(), "checkout", &[String::new(), "payment".into()]);
        assert!(matches!(
            result.unwrap_err(),
            GenerateError::InvalidName(_, _)
        ));
    }

    #[test]
    fn plan_rejects_step_name_with_spaces() {
        let tmp = project();
        let result = plan_wizard(
            tmp.path(),
            "checkout",
            &["step one".into(), "payment".into()],
        );
        assert!(matches!(
            result.unwrap_err(),
            GenerateError::InvalidName(_, _)
        ));
    }

    #[test]
    fn plan_rejects_step_name_with_hyphens() {
        let tmp = project();
        let result = plan_wizard(
            tmp.path(),
            "checkout",
            &["personal-info".into(), "payment".into()],
        );
        assert!(
            matches!(result.unwrap_err(), GenerateError::InvalidName(_, _)),
            "hyphens produce invalid Rust identifiers"
        );
    }

    #[test]
    fn plan_rejects_reserved_step_names() {
        let tmp = project();
        for reserved in &["confirm", "commit", "cancel"] {
            let result = plan_wizard(
                tmp.path(),
                "checkout",
                &[(*reserved).into(), "payment".into()],
            );
            assert!(
                matches!(result.unwrap_err(), GenerateError::Config(_)),
                "'{reserved}' should be rejected as a reserved step name"
            );
        }
    }

    #[test]
    fn plan_rejects_duplicate_normalized_step_names() {
        let tmp = project();
        let result = plan_wizard(
            tmp.path(),
            "checkout",
            &["shipping".into(), "shipping".into(), "review".into()],
        );
        assert!(
            matches!(result.unwrap_err(), GenerateError::Config(_)),
            "duplicate step names should be rejected"
        );
    }

    #[test]
    fn plan_fails_outside_project_root() {
        let tmp = TempDir::new().unwrap(); // no Cargo.toml
        let result = plan_wizard(tmp.path(), "checkout", &steps3());
        assert!(matches!(result.unwrap_err(), GenerateError::NotInProject));
    }

    // ── file emission ───────────────────────────────────────────────

    #[test]
    fn execute_writes_wizard_file() {
        let tmp = project();
        let plan = plan_wizard(tmp.path(), "checkout", &steps3()).unwrap();
        plan.execute(Flags::default()).unwrap();

        let path = tmp.path().join("src/wizards/checkout.rs");
        assert!(path.exists(), "checkout.rs should exist after execute");
        let content = fs::read_to_string(path).unwrap();
        assert!(content.contains("pub async fn show_shipping"));
        assert!(content.contains("pub async fn commit"));
    }

    #[test]
    fn execute_writes_test_file() {
        let tmp = project();
        let plan = plan_wizard(tmp.path(), "checkout", &steps3()).unwrap();
        plan.execute(Flags::default()).unwrap();

        let path = tmp.path().join("tests/checkout_wizard.rs");
        assert!(path.exists(), "test file should exist after execute");
        let content = fs::read_to_string(path).unwrap();
        assert!(content.contains("fn checkout_wizard_happy_path"));
    }

    #[test]
    fn execute_writes_mod_declaration() {
        let tmp = project();
        let plan = plan_wizard(tmp.path(), "checkout", &steps3()).unwrap();
        plan.execute(Flags::default()).unwrap();

        let mod_rs = tmp.path().join("src/wizards/mod.rs");
        assert!(mod_rs.exists(), "mod.rs should exist after execute");
        let content = fs::read_to_string(mod_rs).unwrap();
        assert!(content.contains("pub mod checkout"));
    }

    // ── Cargo.toml dependencies (#4024) ─────────────────────────────

    const NEW_APP_CARGO: &str =
        "[package]\nname=\"x\"\n\n[dependencies]\nautumn-web = \"0.12.0\"\n";

    fn project_with_cargo(cargo: &str) -> TempDir {
        let tmp = TempDir::new().unwrap();
        fs::write(tmp.path().join("Cargo.toml"), cargo).unwrap();
        tmp
    }

    #[test]
    fn execute_adds_serde_and_validator_dependencies() {
        let tmp = project_with_cargo(NEW_APP_CARGO);
        plan_wizard(tmp.path(), "checkout", &steps3())
            .unwrap()
            .execute(Flags::default())
            .unwrap();

        let cargo = fs::read_to_string(tmp.path().join("Cargo.toml")).unwrap();
        assert!(
            cargo.contains("serde = { version = \"1\", features = [\"derive\"] }"),
            "{cargo}"
        );
        assert!(
            cargo.contains("validator = { version = \"0.21\", features = [\"derive\"] }"),
            "{cargo}"
        );
    }

    #[test]
    fn existing_dependencies_are_left_as_written() {
        let cargo = format!(
            "{NEW_APP_CARGO}serde = {{ version = \"1.0.200\", features = [\"derive\", \"rc\"] }}\n\
             validator = {{ version = \"0.21\", features = [\"derive\"] }}\n"
        );
        let tmp = project_with_cargo(&cargo);
        plan_wizard(tmp.path(), "checkout", &steps3())
            .unwrap()
            .execute(Flags::default())
            .unwrap();

        assert_eq!(
            fs::read_to_string(tmp.path().join("Cargo.toml")).unwrap(),
            cargo
        );
    }

    #[test]
    fn destroy_removes_the_dependencies_with_the_last_wizard() {
        let tmp = project_with_cargo(NEW_APP_CARGO);
        let cargo_path = tmp.path().join("Cargo.toml");
        for name in ["checkout", "signup"] {
            plan_wizard(tmp.path(), name, &steps3())
                .unwrap()
                .execute(Flags::default())
                .unwrap();
        }

        plan_wizard(tmp.path(), "checkout", &steps3())
            .unwrap()
            .revert(Flags::default())
            .unwrap();
        let cargo = fs::read_to_string(&cargo_path).unwrap();
        assert!(
            cargo.contains("validator"),
            "signup still needs validator: {cargo}"
        );

        plan_wizard(tmp.path(), "signup", &steps3())
            .unwrap()
            .revert(Flags::default())
            .unwrap();
        assert_eq!(fs::read_to_string(&cargo_path).unwrap(), NEW_APP_CARGO);
        assert!(!tmp.path().join("src/wizards/mod.rs").exists());
    }

    #[test]
    fn destroy_keeps_dependencies_a_surviving_model_needs() {
        let tmp = project_with_cargo(NEW_APP_CARGO);
        let cargo_path = tmp.path().join("Cargo.toml");
        plan_wizard(tmp.path(), "checkout", &steps3())
            .unwrap()
            .execute(Flags::default())
            .unwrap();
        // A generated model names neither crate: `#[model]` expands to
        // `::serde` paths, and its `#[validate(...)]` rules need validator.
        fs::create_dir_all(tmp.path().join("src/models")).unwrap();
        fs::write(
            tmp.path().join("src/models/post.rs"),
            "#[autumn_web::model]\npub struct Post {\n    #[validate(length(min = 1))]\n    pub title: String,\n}\n",
        )
        .unwrap();

        plan_wizard(tmp.path(), "checkout", &steps3())
            .unwrap()
            .revert(Flags::default())
            .unwrap();

        let cargo = fs::read_to_string(&cargo_path).unwrap();
        assert!(
            cargo.contains("serde ="),
            "the model still needs serde: {cargo}"
        );
        assert!(
            cargo.contains("validator ="),
            "the model still needs validator: {cargo}"
        );
    }
}
