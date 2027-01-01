//! The view-tasks web server.
//!
//! One screen, two representations, one action route:
//!
//! | Route | Browser | Native client |
//! |---|---|---|
//! | `GET /` | a full HTML page, rendered through autumn-ui | the `View` tree as JSON (`Accept: application/json`) |
//! | `GET /fixtures/{name}` | a named state of the screen | the same, as JSON |
//! | `POST /_view/action` | htmx posts a form; the answer is out-of-band fragments | posts an `ActionRef` as JSON; the answer is an `ActionOutcome` as JSON |
//! | `GET /generated` | the task list a model wrote as a Constela document, lowered to the same kind of tree, as HTML | the lowered tree as JSON |
//! | `POST /generated/action` | the generated page's buttons; only the actions its allowlist offers | the same, as JSON |
//! | `GET /jobs` | the admin panel's Jobs page, ported to a `View` | the same, as JSON |
//! | `POST /jobs/action` | retry, discard or cancel a job, or read the counters | the same, as JSON |
//! | `GET /members` | the admin panel's list of records, ported to a `View` | the same, as JSON |
//! | `POST /members/list/action` | search the list, or do something with the picked records | the same, as JSON |
//! | `GET /members/new`, `/members/{id}/edit` | the admin panel's create and edit form, ported to a `View` | the same, as JSON |
//! | `POST /members/action` | create or save a record | the same, as JSON |
//!
//! A JSON screen names the path its buttons post to in the
//! [`ACTION_PATH_HEADER`] response header: `/_view/action` for `/` and the
//! fixtures, `/generated/action` for `/generated`. A native client posts that
//! screen's actions there. An action's answer carries no such header: it
//! patches the screen it was posted from, whose path the client already has.
//! An HTML page does not need it either, since its buttons carry their own
//! `hx-post`.
//!
//! Both clients go through Autumn's CSRF check: the `autumn-csrf` cookie that
//! any `GET` sets, echoed in the `X-CSRF-Token` header. [`CsrfOn`] turns the
//! check on in every profile, so the example shows the flow a native client
//! needs even under `dev`.
//!
//! The example has no sign-in. A request names its viewer in the
//! [`VIEWER_HEADER`] header instead, as a stand-in for the role a real app
//! reads from its session, so the server's read-only check can be driven
//! over HTTP.
//!
//! [`generated`] holds the Constela side: the document, its allowlist, and
//! the lowering.

pub mod generated;
pub mod jobs;
pub mod members;
mod pager;
pub mod record_form;
pub mod record_list;

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use autumn_ui::{Document, Unhashed};
use autumn_view::constela::Refusal;
use autumn_view::html::{
    self, FormError, HtmlOptions, VIEW_CSS, VIEW_CSS_PATH, VIEW_JS, VIEW_JS_PATH,
};
use autumn_view::wire::{self, ACTION_PATH_HEADER, Limits, WireError};
use autumn_view::{Action, ActionError, ActionOutcome, ActionRef, Effect, View};
use autumn_web::config::{AutumnConfig, ConfigError, ConfigLoader, TomlEnvConfigLoader};
use autumn_web::extract::Query;
use autumn_web::flash::{FLASH_CSS_PATH, Flash, FlashMessage, flash_messages};
use autumn_web::job::{JobAdminBackend, JobAdminBackendEntry, JobAdminQuery, job_admin_backend};
use autumn_web::prelude::*;
use autumn_web::reexports::axum::body::Bytes;
use autumn_web::reexports::axum::response::{IntoResponse, Response};
use autumn_web::reexports::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use autumn_web::reexports::tokio;
use autumn_web::security::CsrfToken;
use autumn_web::ui::WIDGETS_CSS_PATH;
use autumn_web::{AppState, AutumnError, AutumnResult, Route};
use generated::GENERATED_ACTION_PATH;
use jobs::JobAction;
use members::Members;
use record_list::{ListAction, ListQuery};
use serde::Deserialize;
use view_tasks::{TaskAction, TaskError, Tasks, Viewer, fixtures, handle, page};

/// The path every button posts its action to.
pub const ACTION_PATH: &str = "/_view/action";

/// How long the slow part of an import takes: the example's stand-in for a
/// call to another service.
const IMPORT_TAKES: Duration = Duration::from_millis(600);

/// The request header that names the viewer.
///
/// `read-only` means [`Viewer::ReadOnly`]; anything else, or no header,
/// means [`Viewer::Editor`]. A stand-in for a session's role: a real app
/// never trusts a role the client sends.
pub const VIEWER_HEADER: &str = "x-demo-viewer";

/// Served path of [`PAGE_CSS`].
pub const PAGE_CSS_PATH: &str = "/static/css/view-tasks.css";

/// The page frame: background, text color, font and a centered column.
///
/// The view stylesheet styles only the markup a `View` renders to, so the
/// page sets the rest from the same tokens the native client reads. Without
/// it the browser falls back to its own serif font on white. A page with a
/// table is wider, and a table that still does not fit scrolls in its card.
pub const PAGE_CSS: &str = "\
body{margin:0;background:var(--bg);color:var(--text);font-family:var(--font-family)}
.view-tasks{max-width:44rem;margin:0 auto;padding:var(--space-6) var(--space-4)}
.view-tasks:has(.autumn-view-table){max-width:78rem}
.view-tasks .autumn-card__body{overflow-x:auto}
.view-tasks>.autumn-flash-group{margin-bottom:var(--space-4)}
";

/// The shared task list.
///
/// Every request reads and changes the same list. It lives in memory, so a
/// restart brings back the seed tasks.
#[derive(Debug, Default)]
pub struct Store(Mutex<Tasks>);

impl Store {
    /// A store that starts with `tasks`.
    #[must_use]
    pub const fn new(tasks: Tasks) -> Self {
        Self(Mutex::new(tasks))
    }

    /// Run `f` with the list locked.
    ///
    /// A handler that panicked while it held the lock poisons it. The list is
    /// plain data and every change to it is one call, so the next request
    /// takes the list as it is rather than failing for good.
    pub fn with<R>(&self, f: impl FnOnce(&mut Tasks) -> R) -> R {
        let mut tasks = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        f(&mut tasks)
    }
}

/// Put a [`Store`] with the seed tasks into the app state.
pub fn install(state: &AppState) {
    state.insert_extension(Store::new(Tasks::seed()));
    state.insert_extension(Members::default());
    state.insert_extension(JobAdminBackendEntry(Arc::new(jobs::SampleJobs::default())));
}

/// Every route of the example.
#[must_use]
pub fn routes() -> Vec<Route> {
    routes![
        index,
        fixture,
        action,
        generated_page,
        generated_action,
        jobs_page,
        jobs_action,
        members_page,
        members_list_action,
        new_member_page,
        edit_member_page,
        members_action,
        view_css,
        view_js,
        page_css
    ]
}

/// Autumn's usual config load (`autumn.toml`, profile files, `AUTUMN_*`
/// variables), with CSRF protection forced on.
///
/// The `dev` profile turns CSRF off. This example exists to show the flow a
/// browser and a native client both go through, so it keeps the check on in
/// every profile, wherever the binary starts.
#[derive(Debug, Clone, Copy, Default)]
pub struct CsrfOn;

impl ConfigLoader for CsrfOn {
    async fn load(&self) -> Result<AutumnConfig, ConfigError> {
        let mut config = TomlEnvConfigLoader::new().load().await?;
        config.security.csrf.enabled = true;
        Ok(config)
    }
}

/// The task list: HTML for a browser, the `View` as JSON for a native client.
#[get("/")]
#[public]
async fn index(
    State(state): State<AppState>,
    negotiate: Negotiate,
    headers: HeaderMap,
    csrf: Option<CsrfToken>,
) -> AutumnResult<Response> {
    let who = viewer(&headers);
    let view = store(&state)?.with(|tasks| page(tasks, who));
    screen(
        "Tasks",
        &view,
        negotiate.format(),
        csrf.as_ref(),
        ACTION_PATH,
    )
}

/// A named state of the screen.
///
/// A fixture is a specimen with its own task list, not the shared one, so its
/// buttons are drawn disabled: a live button would act on a different task
/// from the one its label names.
#[get("/fixtures/{name}")]
#[public]
async fn fixture(
    name: Path<String>,
    negotiate: Negotiate,
    csrf: Option<CsrfToken>,
) -> AutumnResult<Response> {
    let (tasks, viewer) =
        fixtures::get(&name).ok_or_else(|| AutumnError::not_found_msg("no such fixture"))?;
    let title = format!("Tasks: {}", name.as_str());
    let mut view = page(&tasks, viewer);
    inert(&mut view);
    screen(
        &title,
        &view,
        negotiate.format(),
        csrf.as_ref(),
        ACTION_PATH,
    )
}

/// Run one action and answer with the regions it changed.
///
/// The body is a form (`application/x-www-form-urlencoded`, as htmx posts
/// it) or JSON (an `ActionRef`, as a native client posts it). The answer is
/// JSON when the client asks for it, else htmx out-of-band fragments.
#[post("/_view/action")]
#[public]
async fn action(
    State(state): State<AppState>,
    negotiate: Negotiate,
    headers: HeaderMap,
    body: Bytes,
) -> AutumnResult<Response> {
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok());
    let action = decode_action(content_type, &body)
        .and_then(|action| TaskAction::from_ref(&action).map_err(Refused::Action))
        .map_err(Refused::into_error)?;
    if action == TaskAction::FinishImport {
        tokio::time::sleep(IMPORT_TAKES).await;
    }
    let outcome = store(&state)?
        .with(|tasks| handle(tasks, viewer(&headers), action))
        .map_err(|err| Refused::Task(err).into_error())?;
    answer(&outcome, negotiate.format(), ACTION_PATH)
}

/// The generated task list: a Constela document evaluated against the store
/// and lowered to a `View`, HTML for a browser and JSON for a native client.
///
/// A document that does not lower answers `422` with Constela's repair JSON.
#[get("/generated")]
#[public]
async fn generated_page(
    State(state): State<AppState>,
    negotiate: Negotiate,
    headers: HeaderMap,
    csrf: Option<CsrfToken>,
) -> AutumnResult<Response> {
    let who = viewer(&headers);
    let view = store(&state)?.with(|tasks| generated::page(tasks, who))?;
    screen(
        "Tasks (generated)",
        &view,
        negotiate.format(),
        csrf.as_ref(),
        GENERATED_ACTION_PATH,
    )
}

/// Run an action the generated page offers, and answer with the page
/// regenerated.
///
/// The posted action must be one the page's allowlist offers (`403`
/// otherwise) and must decode (`422`). The handler's own checks still apply:
/// a read-only viewer is `403` and an unknown task `404`. The answer replaces
/// the one region the app wraps the generated view in. A title the app refuses
/// comes back in the form with the reason, and the focus stays in the form.
#[post("/generated/action")]
#[public]
async fn generated_action(
    State(state): State<AppState>,
    negotiate: Negotiate,
    headers: HeaderMap,
    body: Bytes,
) -> AutumnResult<Response> {
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok());
    let offers = generated::actions()?;
    let action = decode_action(content_type, &body)
        .and_then(|action| offers.decode(&action).map_err(Refused::Offer))
        .map_err(Refused::into_error)?;
    let who = viewer(&headers);
    let adds = matches!(action, TaskAction::Add(_));
    let draft = generated::Draft::after(&action);
    let view = store(&state)?.with(|tasks| {
        handle(tasks, who, action).map_err(|err| Refused::Task(err).into_error())?;
        let document = generated::document()?;
        generated::lower(document, tasks, who, &draft)
    })?;
    let mut outcome = ActionOutcome::new().replace(generated::region_key()?, view);
    if adds {
        outcome = outcome.effect(generated::focus_title()?);
    }
    answer(&outcome, negotiate.format(), GENERATED_ACTION_PATH)
}

/// Which page of each job list to show.
#[derive(Debug, Deserialize)]
#[serde(default)]
struct JobsQuery {
    #[serde(rename = "enqueued_page")]
    enqueued: u64,
    #[serde(rename = "scheduled_page")]
    scheduled: u64,
    #[serde(rename = "running_page")]
    running: u64,
    #[serde(rename = "completed_page")]
    completed: u64,
    #[serde(rename = "failed_page")]
    failed: u64,
    #[serde(rename = "per_page")]
    size: u64,
}

impl Default for JobsQuery {
    fn default() -> Self {
        Self {
            enqueued: 1,
            scheduled: 1,
            running: 1,
            completed: 1,
            failed: 1,
            size: 5,
        }
    }
}

impl From<JobsQuery> for JobAdminQuery {
    fn from(query: JobsQuery) -> Self {
        Self {
            enqueued_page: query.enqueued.max(1),
            scheduled_page: query.scheduled.max(1),
            running_page: query.running.max(1),
            completed_page: query.completed.max(1),
            failed_page: query.failed.max(1),
            per_page: query.size.clamp(1, 100),
        }
    }
}

/// The admin panel's Jobs page as a `View`; see [`jobs`].
#[get("/jobs")]
#[public]
async fn jobs_page(
    State(state): State<AppState>,
    query: Query<JobsQuery>,
    negotiate: Negotiate,
    csrf: Option<CsrfToken>,
) -> AutumnResult<Response> {
    let Query(query) = query;
    let snapshot = job_backend(&state)?.snapshot(query.into()).await?;
    let view = jobs::page(&snapshot).map_err(internal)?;
    screen(
        "Jobs",
        &view,
        negotiate.format(),
        csrf.as_ref(),
        jobs::ACTION_PATH,
    )
}

/// Retry, discard or cancel a job, or read the counters again, and answer with the counters and the lists
/// that changed. As in the original, the lists go back to their first page.
#[post("/jobs/action")]
#[public]
async fn jobs_action(
    State(state): State<AppState>,
    negotiate: Negotiate,
    headers: HeaderMap,
    body: Bytes,
) -> AutumnResult<Response> {
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok());
    let action = decode_action(content_type, &body)
        .and_then(|action| JobAction::decode(&action).map_err(Refused::Action))
        .map_err(Refused::into_error)?;
    let backend = job_backend(&state)?;
    action.run(backend.as_ref()).await?;
    let snapshot = backend.snapshot(JobsQuery::default().into()).await?;
    let outcome = jobs::outcome(&action, &snapshot).map_err(internal)?;
    answer(&outcome, negotiate.format(), jobs::ACTION_PATH)
}

fn job_backend(state: &AppState) -> AutumnResult<Arc<dyn JobAdminBackend>> {
    job_admin_backend(state)
        .ok_or_else(|| AutumnError::service_unavailable_msg("job runtime is not initialized"))
}

/// The admin panel's list of records as a `View`; see [`record_list`].
#[get("/members")]
#[public]
async fn members_page(
    State(state): State<AppState>,
    query: Query<Vec<(String, String)>>,
    negotiate: Negotiate,
    csrf: Option<CsrfToken>,
    flash: Flash,
) -> AutumnResult<Response> {
    let pairs = query
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()));
    let query = ListQuery::read(pairs, &members::fields());
    let view = members::list(&*members(&state)?, &query).map_err(internal)?;
    let format = negotiate.format();
    // A native client shows the message itself, so only a page takes it.
    let messages = match format {
        Format::Html => flash.consume().await,
        Format::Json => Vec::new(),
    };
    screen_after(
        &messages,
        "Members",
        &view,
        format,
        csrf.as_ref(),
        members::LIST_ACTION_PATH,
    )
}

/// Search the list, or do something with the records a user picked. An action
/// that cannot be undone answers with a question first, and with the rest of
/// the action for a yes. Nothing waits on the server in between.
#[post("/members/list/action")]
#[public]
async fn members_list_action(
    State(state): State<AppState>,
    negotiate: Negotiate,
    headers: HeaderMap,
    flash: Flash,
    body: Bytes,
) -> AutumnResult<Response> {
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok());
    let actions = members::actions();
    let action = decode_action(content_type, &body)
        .and_then(|action| {
            ListAction::decode(&action, &members::fields(), &actions).map_err(Refused::Action)
        })
        .map_err(Refused::into_error)?;
    let members = members(&state)?;
    let outcome = action
        .answer(members::PATH, &actions, |name, ids| {
            members.apply(name, ids)
        })
        .map_err(internal)?;
    answer_with(
        &outcome,
        negotiate.format(),
        &flash,
        members::LIST_ACTION_PATH,
    )
    .await
}

/// The admin panel's create form as a `View`; see [`record_form`].
#[get("/members/new")]
#[public]
async fn new_member_page(negotiate: Negotiate, csrf: Option<CsrfToken>) -> AutumnResult<Response> {
    let form = members::form(None, None);
    let view = form.page().map_err(internal)?;
    let format = negotiate.format();
    screen(
        &form.title(),
        &view,
        format,
        csrf.as_ref(),
        members::ACTION_PATH,
    )
}

/// The admin panel's edit form as a `View`; see [`record_form`].
#[get("/members/{id}/edit")]
#[public]
async fn edit_member_page(
    State(state): State<AppState>,
    id: Path<i64>,
    negotiate: Negotiate,
    csrf: Option<CsrfToken>,
) -> AutumnResult<Response> {
    let record = members(&state)?.get(*id).ok_or_else(no_member)?;
    let form = members::form(Some(*id), Some(&record));
    let view = form.page().map_err(internal)?;
    let format = negotiate.format();
    screen(
        &form.title(),
        &view,
        format,
        csrf.as_ref(),
        members::ACTION_PATH,
    )
}

/// Create or save a record, and answer with the list and a message that says
/// so. The message waits in the session for the next page: see [`Flash`]. A
/// native client reads it from the outcome. A record the app refuses answers with the form, what the user typed and each reason.
#[post("/members/action")]
#[public]
async fn members_action(
    State(state): State<AppState>,
    negotiate: Negotiate,
    headers: HeaderMap,
    flash: Flash,
    body: Bytes,
) -> AutumnResult<Response> {
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok());
    let action = decode_action(content_type, &body).map_err(Refused::into_error)?;
    let id = record_form::target(&action).map_err(|err| Refused::Action(err).into_error())?;
    let members = members(&state)?;
    let record = match id {
        Some(id) => Some(members.get(id).ok_or_else(no_member)?),
        None => None,
    };
    let form = members::form(id, record.as_ref());
    let outcome = match form.read(&action) {
        Ok(data) => {
            if !members.save(id, data) {
                return Err(no_member());
            }
            ActionOutcome::new().effect(Effect::navigate_with(members::PATH, form.saved()))
        }
        Err(problems) => form.refused(&action, &problems).map_err(internal)?,
    };
    answer_with(&outcome, negotiate.format(), &flash, members::ACTION_PATH).await
}

fn members(state: &AppState) -> AutumnResult<Arc<Members>> {
    state
        .extension::<Members>()
        .ok_or_else(|| AutumnError::internal_server_error_msg("the sample records are missing"))
}

fn no_member() -> AutumnError {
    AutumnError::not_found_msg("no such member")
}

/// The layout rules the rendered markup uses.
#[get("/static/css/autumn-view.css")]
#[public]
async fn view_css() -> Response {
    (
        [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
        VIEW_CSS,
    )
        .into_response()
}

/// The script behind the checkbox that picks every row of a table.
#[get("/static/js/autumn-view.js")]
#[public]
async fn view_js() -> Response {
    (
        [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
        VIEW_JS,
    )
        .into_response()
}

/// The page frame rules, [`PAGE_CSS`].
#[get("/static/css/view-tasks.css")]
#[public]
async fn page_css() -> Response {
    (
        [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
        PAGE_CSS,
    )
        .into_response()
}

/// The viewer a request names in [`VIEWER_HEADER`].
#[must_use]
pub fn viewer(headers: &HeaderMap) -> Viewer {
    match headers.get(VIEWER_HEADER).map(HeaderValue::as_bytes) {
        Some(b"read-only") => Viewer::ReadOnly,
        _ => Viewer::Editor,
    }
}

/// Disable every button in `view`. A form whose submit button is disabled does
/// not submit on Enter either.
pub fn inert(view: &mut View) {
    match view {
        View::Button { disabled, .. } | View::Submit { disabled, .. } => *disabled = true,
        View::Region { child, .. } | View::Form { child, .. } | View::Details { child, .. } => {
            inert(child);
        }
        View::Stack { children, .. } | View::Row { children, .. } => {
            children.iter_mut().for_each(inert);
        }
        View::Card { body, footer, .. } => body.iter_mut().chain(footer).for_each(inert),
        View::List { items, .. } => items.iter_mut().for_each(|item| inert(&mut item.view)),
        View::Table { rows, .. } => rows
            .iter_mut()
            .flat_map(|row| &mut row.cells)
            .for_each(inert),
        View::Heading { .. }
        | View::Text { .. }
        | View::Stat { .. }
        | View::Input { .. }
        | View::Select { .. }
        | View::Checkbox { .. }
        | View::Link { .. }
        // It only reads.
        | View::Refresh { .. }
        | View::Empty { .. }
        | View::Raw { .. } => {}
    }
}

fn store(state: &AppState) -> AutumnResult<Arc<Store>> {
    state
        .extension::<Store>()
        .ok_or_else(|| AutumnError::internal_server_error_msg("the task store is not installed"))
}

/// Why an action was refused, and so which status answers it.
#[derive(Debug)]
pub enum Refused {
    /// The body is larger than [`Limits::action`] allows.
    TooLarge(usize),
    /// The body is neither a form nor JSON.
    UnsupportedType,
    /// The JSON body is not UTF-8.
    NotUtf8,
    /// The JSON did not decode.
    Wire(WireError),
    /// The form did not decode.
    Form(FormError),
    /// The action is not one of the app's.
    Action(ActionError),
    /// The generated page does not offer the action, or it does not decode.
    Offer(Refusal),
    /// The app refused to run it.
    Task(TaskError),
}

impl Refused {
    /// The status that answers this refusal.
    #[must_use]
    pub const fn status(&self) -> StatusCode {
        match self {
            Self::TooLarge(_) => StatusCode::PAYLOAD_TOO_LARGE,
            Self::UnsupportedType => StatusCode::UNSUPPORTED_MEDIA_TYPE,
            Self::NotUtf8 | Self::Wire(_) | Self::Form(_) | Self::Action(_) => {
                StatusCode::BAD_REQUEST
            }
            Self::Offer(refusal) => refusal.http_status(),
            Self::Task(TaskError::ReadOnly) => StatusCode::FORBIDDEN,
            Self::Task(TaskError::NotFound(_)) => StatusCode::NOT_FOUND,
        }
    }

    fn message(&self) -> String {
        match self {
            Self::TooLarge(len) => format!("an action of {len} bytes is over the limit"),
            Self::UnsupportedType => {
                "post the action as application/json or a urlencoded form".to_owned()
            }
            Self::NotUtf8 => "the JSON body is not UTF-8".to_owned(),
            Self::Wire(err) => err.to_string(),
            Self::Form(err) => err.to_string(),
            Self::Action(err) => err.to_string(),
            Self::Offer(err) => err.to_string(),
            Self::Task(err) => err.to_string(),
        }
    }

    fn into_error(self) -> AutumnError {
        AutumnError::bad_request_msg(self.message()).with_status(self.status())
    }
}

/// Decode a posted action by its content type.
///
/// # Errors
///
/// [`Refused`] when the body is too large, of another type, or malformed.
pub fn decode_action(content_type: Option<&str>, body: &[u8]) -> Result<ActionRef, Refused> {
    let limits = Limits::action();
    if body.len() > limits.max_bytes {
        return Err(Refused::TooLarge(body.len()));
    }
    let essence = content_type
        .and_then(|value| value.split(';').next())
        .map(|value| value.trim().to_ascii_lowercase());
    match essence.as_deref() {
        Some("application/json") => {
            let text = std::str::from_utf8(body).map_err(|_| Refused::NotUtf8)?;
            wire::decode_action(text, &limits).map_err(Refused::Wire)
        }
        Some("application/x-www-form-urlencoded") => {
            html::action_from_form(form_urlencoded::parse(body).into_owned()).map_err(Refused::Form)
        }
        _ => Err(Refused::UnsupportedType),
    }
}

/// A screen as JSON or as a full page whose buttons post to `action_path`.
/// The JSON names `action_path` in [`ACTION_PATH_HEADER`].
fn screen(
    title: &str,
    view: &View,
    format: Format,
    csrf: Option<&CsrfToken>,
    action_path: &'static str,
) -> AutumnResult<Response> {
    screen_after(&[], title, view, format, csrf, action_path)
}

/// [`screen`], with what the last action left to say above a page.
fn screen_after(
    messages: &[FlashMessage],
    title: &str,
    view: &View,
    format: Format,
    csrf: Option<&CsrfToken>,
    action_path: &'static str,
) -> AutumnResult<Response> {
    match format {
        Format::Json => {
            let json = wire::encode(view).map_err(internal)?;
            let mut response = respond("application/json", json);
            response.headers_mut().insert(
                HeaderName::from_static(ACTION_PATH_HEADER),
                HeaderValue::from_static(action_path),
            );
            Ok(response)
        }
        Format::Html => {
            let body = html::render(view, &options(action_path)).map_err(internal)?;
            let mut document = Document::new(
                title,
                maud::html! { main class="view-tasks" { (flash_messages(messages)) (body) } },
            )
            .stylesheet(WIDGETS_CSS_PATH)
            .stylesheet(FLASH_CSS_PATH)
            .stylesheet(VIEW_CSS_PATH)
            .stylesheet(PAGE_CSS_PATH)
            .script(HTMX_JS_PATH)
            .script(HTMX_CSRF_JS_PATH)
            .script(VIEW_JS_PATH);
            if let Some(token) = csrf {
                document = document.csrf_token(token.token());
            }
            Ok(respond(
                "text/html; charset=utf-8",
                document.render(&Unhashed).into_string(),
            ))
        }
    }
}

/// An outcome as JSON, or as htmx fragments with htmx's effect headers. The
/// fragments' buttons post to `action_path`.
fn answer(outcome: &ActionOutcome, format: Format, action_path: &str) -> AutumnResult<Response> {
    outcome.check().map_err(internal)?;
    match format {
        Format::Json => {
            let json = wire::encode(outcome).map_err(internal)?;
            Ok(respond("application/json", json))
        }
        Format::Html => {
            let fragments =
                html::outcome_fragments(outcome, &options(action_path)).map_err(internal)?;
            let mut response = respond("text/html; charset=utf-8", fragments.into_string());
            for (name, value) in html::htmx_headers(outcome).map_err(internal)? {
                let name = HeaderName::from_bytes(name.as_bytes()).map_err(internal)?;
                let value = HeaderValue::from_str(&value).map_err(internal)?;
                response.headers_mut().insert(name, value);
            }
            Ok(response)
        }
    }
}

/// [`answer`], with the outcome's message kept in the session for the next
/// page. A native client reads it from the outcome.
async fn answer_with(
    outcome: &ActionOutcome,
    format: Format,
    flash: &Flash,
    action_path: &str,
) -> AutumnResult<Response> {
    if let (Format::Html, Some(message)) = (format, outcome.message()) {
        flash.success(message).await;
    }
    answer(outcome, format, action_path)
}

fn respond(content_type: &'static str, body: String) -> Response {
    (
        [
            (header::CONTENT_TYPE, content_type),
            (header::VARY, "Accept"),
        ],
        body,
    )
        .into_response()
}

const fn options(action_path: &str) -> HtmlOptions<'_> {
    HtmlOptions { action_path }
}

fn internal(err: impl std::fmt::Display) -> AutumnError {
    AutumnError::internal_server_error_msg(err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_var_in_page_css_is_declared_in_tokens_css() {
        let tokens = include_str!("../../../../crates/autumn-ui/src/tokens.css");
        for part in PAGE_CSS.split("var(").skip(1) {
            let name = part.split(')').next().unwrap_or_default();
            assert!(
                tokens.contains(&format!("{name}:")),
                "{name} is not in tokens.css"
            );
        }
        assert!(PAGE_CSS.contains("font-family:var(--font-family)"));
        assert!(PAGE_CSS.contains("background:var(--bg)"));
    }

    #[test]
    fn statuses_follow_the_refusal() {
        assert_eq!(
            Refused::Task(TaskError::ReadOnly).status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            Refused::Task(TaskError::NotFound(9)).status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            Refused::Form(FormError::MissingAction).status(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            Refused::Action(ActionError::Unknown { name: "x".into() }).status(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(Refused::NotUtf8.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            Refused::UnsupportedType.status(),
            StatusCode::UNSUPPORTED_MEDIA_TYPE
        );
        assert_eq!(Refused::TooLarge(1).status(), StatusCode::PAYLOAD_TOO_LARGE);
    }

    #[test]
    fn decode_reads_json_and_forms_by_content_type() {
        let expected = ActionRef::new("task.toggle")
            .and_then(|a| a.with("id", "2"))
            .expect("valid");
        let json = br#"{"name":"task.toggle","fields":[["id","2"]]}"#;
        assert_eq!(
            decode_action(Some("application/json; charset=utf-8"), json).ok(),
            Some(expected.clone())
        );
        let form = b"_action=task.toggle&f.id=2&_csrf=abc";
        assert_eq!(
            decode_action(Some("application/x-www-form-urlencoded"), form).ok(),
            Some(expected)
        );
    }

    #[test]
    fn decode_refuses_other_types_large_bodies_and_bad_json() {
        assert!(matches!(
            decode_action(Some("text/plain"), b"x"),
            Err(Refused::UnsupportedType)
        ));
        assert!(matches!(
            decode_action(None, b"x"),
            Err(Refused::UnsupportedType)
        ));
        let big = vec![b' '; Limits::action().max_bytes + 1];
        assert!(matches!(
            decode_action(Some("application/json"), &big),
            Err(Refused::TooLarge(_))
        ));
        assert!(matches!(
            decode_action(Some("application/json"), b"{"),
            Err(Refused::Wire(_))
        ));
        assert!(matches!(
            decode_action(Some("application/json"), &[0xff, 0xfe]),
            Err(Refused::NotUtf8)
        ));
    }
}
