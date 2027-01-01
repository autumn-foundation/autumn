//! The window's state: where screens come from, the screen on show, and the
//! requests in flight.
//!
//! Network and file I/O run on GPUI's background executor. The UI thread
//! only applies results, so a slow server never stalls a frame.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use autumn_view::wire::{self, Limits};
use autumn_view::{ActionOutcome, ActionRef, Key, Space, View};
use gpui::{
    App, ClickEvent, Context, Entity, FocusHandle, FontWeight, IntoElement, Point, Render, Role,
    ScrollHandle, Styled, Subscription, Task, Window, div, prelude::*, px, rgb,
};

use crate::apply::{self, Next, apply};
use crate::ask::Ask;
use crate::controls::FILL_IN;
use crate::field::{Field, FieldEvent};
use crate::net::{self, NetError, Origin, Request, Session};
use crate::render::{Painter, error_panel};
use crate::theme::{Theme, space};

/// The keyboard actions the window binds: Tab and Shift-Tab move focus.
mod keys {
    // GPUI's `actions!` derives `PartialEq` without `Eq` on the unit structs
    // it generates.
    #![allow(clippy::derive_partial_eq_without_eq)]
    gpui::actions!(view_tasks, [FocusNext, FocusPrev]);
}

pub use keys::{FocusNext, FocusPrev};

/// The widest the screen's column grows, in pixels.
const COLUMN_PX: f32 = 760.0;
/// The same for a screen with a table, as the web page has it.
const WIDE_COLUMN_PX: f32 = 1248.0;

/// Where screens come from.
pub enum Source {
    /// An Autumn app.
    Remote {
        /// The app's origin, for the status bar.
        origin: String,
        /// The app's origin and the cookies it set. Requests run on worker
        /// threads, so it is shared.
        session: Arc<Mutex<Session>>,
        /// The HTTP agent. It is cheap to clone and pools connections.
        agent: ureq::Agent,
    },
    /// A JSON file. Clicks are logged and not sent anywhere.
    File(PathBuf),
}

impl Source {
    /// A source that talks to the app at `origin`.
    #[must_use]
    pub fn remote(origin: Origin) -> Self {
        let session = Session::new(origin);
        Self::Remote {
            origin: session.origin().as_str().to_owned(),
            session: Arc::new(Mutex::new(session)),
            agent: net::agent(),
        }
    }
}

/// What the window shows.
enum Screen {
    /// The first screen has not arrived.
    Loading,
    /// The first screen, or a retry of it, failed.
    Failed(String),
    /// A screen, and where its actions post.
    Ready(Loaded),
}

impl Screen {
    /// The request that runs `action` from the screen on show: a POST to the
    /// path that screen named. It is built when the action starts, so a
    /// screen that loads while the action is in flight cannot change where
    /// it goes.
    fn action_request(&self, session: &Session, action: &ActionRef) -> Result<Request, String> {
        match self {
            Self::Ready(shown) => session
                .action(&shown.action_path, action)
                .map_err(|e| e.to_string()),
            Self::Loading | Self::Failed(_) => Err("no screen is on show".to_owned()),
        }
    }
}

/// What the client keeps for one control between frames.
pub enum Slot {
    /// An input.
    Text {
        /// The text field that draws it.
        field: Entity<Field>,
        /// Keeps the window listening to it.
        _events: Subscription,
    },
    /// A select or a checkbox: what has the focus while the user is on it.
    Focus(FocusHandle),
}

impl Slot {
    /// What has the focus while the user is on the control.
    #[must_use]
    pub fn focus_handle(&self, cx: &App) -> FocusHandle {
        match self {
            Self::Text { field, .. } => field.read(cx).focus_handle().clone(),
            Self::Focus(handle) => handle.clone(),
        }
    }
}

/// The controls on screen, by the key of their form and their name.
pub type Fields = HashMap<(Key, Key), Slot>;

/// The actions the screen on show runs by itself. Dropping a task stops it.
#[derive(Default)]
struct Refreshes {
    wanted: Vec<(u16, ActionRef)>,
    _tasks: Vec<Task<()>>,
    /// Whether the last run failed, so the screen may be out of date.
    stale: bool,
}

/// A line above the screen.
struct Notice {
    error: bool,
    text: String,
}

/// The window's root view.
#[allow(clippy::struct_excessive_bools)] // Each one is a fact of its own.
pub struct Client {
    source: Source,
    theme: Theme,
    screen: Screen,
    /// The path of the screen on show. Before the first screen arrives,
    /// the path being loaded.
    path: String,
    notice: Option<Notice>,
    /// Whether a screen is loading.
    loading: bool,
    /// Whether an action is in flight. Button clicks wait for both.
    acting: bool,
    /// Bumped by every load, so a reply that a later load overtook is
    /// dropped.
    generation: u64,
    /// Bumped by every action, so a refresh that an action overtook is
    /// dropped: it may hold what the action has changed.
    actions: u64,
    refreshes: Refreshes,
    focus: FocusHandle,
    fields: Fields,
    /// The details that are open.
    open: HashSet<Key>,
    /// The select whose options show.
    choosing: Option<(Key, Key)>,
    /// The required control that stopped the last submit.
    missing: Option<(Key, Key)>,
    /// The input that takes the focus in the next frame.
    focus_next: Option<(Key, Key)>,
    /// How far the screen is scrolled.
    scroll: ScrollHandle,
    /// The focus has just moved, so the next frame scrolls to it.
    reveal: bool,
    /// Keep an error above the screen while the screen is loaded again.
    keep_error: bool,
    /// What an action left to say on the screen it opened, until that shows.
    arriving: Option<String>,
    /// What an action asks before the rest of it runs. Nothing else runs
    /// until the user answers.
    asking: Option<Ask>,
}

impl Client {
    /// A client that shows the screen at `path` from `source`, and starts
    /// loading it.
    pub fn new(
        source: Source,
        path: String,
        theme: Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let notice = match &source {
            Source::File(file) => Some(Notice {
                error: false,
                text: format!(
                    "Offline: drawing {}. Clicks are logged, not sent.",
                    file.display()
                ),
            }),
            Source::Remote { .. } => None,
        };
        let mut client = Self {
            source,
            theme,
            screen: Screen::Loading,
            path: path.clone(),
            notice,
            loading: false,
            acting: false,
            generation: 0,
            actions: 0,
            refreshes: Refreshes::default(),
            focus,
            fields: Fields::new(),
            open: HashSet::new(),
            choosing: None,
            missing: None,
            focus_next: None,
            scroll: ScrollHandle::new(),
            reveal: false,
            keep_error: false,
            arriving: None,
            asking: None,
        };
        client.load(path, cx);
        client
    }

    /// Show the screen at `path`. Off the UI thread: the current screen stays
    /// up, or the loading state shows, until the new one arrives.
    pub fn navigate(&mut self, path: String, cx: &mut Context<Self>) {
        if self.acting {
            // The action's outcome patches the screen it was clicked on, so
            // that screen stays until the outcome arrives.
            eprintln!("busy, link dropped: {path}");
            return;
        }
        if let Source::File(_) = self.source {
            eprintln!("link (offline, not followed): {path}");
            self.notice = Some(Notice {
                error: false,
                text: format!("Offline: would open {path}"),
            });
            cx.notify();
            return;
        }
        self.load(path, cx);
    }

    /// Run `action` on the server and apply its outcome. A click while a
    /// screen loads or another action runs is dropped.
    pub fn run_action(&mut self, action: &ActionRef, cx: &mut Context<Self>) {
        self.start(action, false, cx);
    }

    /// How wide the screen's column may grow.
    fn column_px(&self) -> f32 {
        let mut width = COLUMN_PX;
        if let Screen::Ready(Loaded { view, .. }) = &self.screen {
            view.walk(&mut |node| {
                if matches!(node, View::Table { .. }) {
                    width = WIDE_COLUMN_PX;
                }
            });
        }
        width
    }

    /// Enter in an input of the form keyed `form`.
    fn enter(&mut self, form: &Key, cx: &mut Context<Self>) {
        if let Screen::Ready(Loaded { view, .. }) = &self.screen
            && apply::enter_submits(view, form)
        {
            self.submit(form, cx);
        }
    }

    /// Submit the form keyed `form` with what its inputs hold. As in a
    /// browser, a required control with nothing in it stops this and takes the
    /// focus.
    pub fn submit(&mut self, form: &Key, cx: &mut Context<Self>) {
        let Screen::Ready(Loaded { view, .. }) = &self.screen else {
            return;
        };
        if let Some(name) = apply::missing(view, form) {
            let key = (form.clone(), name);
            self.warn(Some(&key), cx);
            self.focus_next = Some(key);
            return;
        }
        if let Some(action) = apply::submission(view, form) {
            self.run_action(&action, cx);
        }
    }

    /// Say at the control `missing` that it stopped a submit, and nowhere
    /// else.
    fn warn(&mut self, missing: Option<&(Key, Key)>, cx: &mut Context<Self>) {
        let old = std::mem::replace(&mut self.missing, missing.cloned());
        for (key, warning) in [(old.as_ref(), None), (missing, Some(FILL_IN))] {
            if let Some(Slot::Text { field, .. }) = key.and_then(|key| self.fields.get(key)) {
                field.update(cx, |field, cx| field.warn(warning, cx));
            }
        }
        cx.notify();
    }

    /// Take the warning at the control `name` back once it changes.
    fn changed(&mut self, form: &Key, name: &Key, cx: &mut Context<Self>) {
        if self
            .missing
            .as_ref()
            .is_some_and(|(f, n)| f == form && n == name)
        {
            self.warn(None, cx);
        }
    }

    /// Give each control on screen its slot, with the text the tree holds,
    /// and drop the slots of controls that are gone. A control that is still
    /// there keeps its slot, and so the focus.
    fn sync_fields(&mut self, cx: &mut Context<Self>) {
        self.choosing = None;
        self.missing = None;
        let Screen::Ready(Loaded { view, .. }) = &self.screen else {
            self.fields.clear();
            return;
        };
        let mut old = std::mem::take(&mut self.fields);
        for (form, control) in apply::inputs(view) {
            let Some((name, _)) = control.control() else {
                continue;
            };
            let key = (form.clone(), name.clone());
            let typed = matches!(control, View::Input { .. });
            let slot = old
                .remove(&key)
                .filter(|slot| typed == matches!(slot, Slot::Text { .. }))
                .unwrap_or_else(|| {
                    if !typed {
                        return Slot::Focus(cx.focus_handle().tab_stop(true));
                    }
                    let theme = self.theme.clone();
                    let field = cx.new(|cx| Field::new(theme, cx));
                    let (form, name) = key.clone();
                    let events = cx.subscribe(&field, move |client, _, event, cx| {
                        client.field_event(&form, &name, event, cx);
                    });
                    Slot::Text {
                        field,
                        _events: events,
                    }
                });
            if let Slot::Text { field, .. } = &slot {
                field.update(cx, |field, cx| field.show(control, cx));
            }
            self.fields.insert(key, slot);
        }
    }

    /// Set the select or the checkbox `name` of the form keyed `form`, and
    /// close the options that showed.
    pub fn set(
        &mut self,
        form: &Key,
        name: &Key,
        value: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.choosing = None;
        if let Screen::Ready(Loaded { view, .. }) = &mut self.screen {
            view.fill(form, name, value);
        }
        self.changed(form, name, cx);
        // The option that had the focus is gone.
        if let Some(slot) = self.fields.get(&(form.clone(), name.clone())) {
            window.focus(&slot.focus_handle(cx), cx);
        }
        cx.notify();
    }

    /// Pick the row `row` of the table that sends `name`, or every row when
    /// there is none, or take the pick back.
    pub fn pick(
        &mut self,
        form: &Key,
        name: &Key,
        row: Option<&Key>,
        picked: bool,
        cx: &mut Context<Self>,
    ) {
        if let Screen::Ready(Loaded { view, .. }) = &mut self.screen {
            match row {
                Some(row) => view.pick(form, name, row, picked),
                None => view.pick_all(form, name, picked),
            };
        }
        cx.notify();
    }

    /// Take the answer to the question, and run the rest of the action on a
    /// yes.
    pub fn answer(&mut self, yes: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ask) = self.asking.take() {
            ask.give_back(window, cx);
            if yes {
                self.run_action(&ask.rest, cx);
            }
        }
        cx.notify();
    }

    /// Show the options of the select `name` of the form keyed `form`, or
    /// hide them.
    pub fn choose(&mut self, form: &Key, name: &Key, cx: &mut Context<Self>) {
        let select = (form.clone(), name.clone());
        self.choosing = (self.choosing.as_ref() != Some(&select)).then_some(select);
        cx.notify();
    }

    /// Keep the tree equal to what the user typed, so a submit reads the
    /// tree alone.
    fn field_event(&mut self, form: &Key, name: &Key, event: &FieldEvent, cx: &mut Context<Self>) {
        match event {
            FieldEvent::Changed(text) => {
                if let Screen::Ready(Loaded { view, .. }) = &mut self.screen {
                    view.fill(form, name, text);
                }
                self.changed(form, name, cx);
            }
            FieldEvent::Submit => self.enter(form, cx),
        }
    }

    /// Open the details keyed `key`, or close them.
    pub fn toggle(&mut self, key: &Key, cx: &mut Context<Self>) {
        if !self.open.remove(key) {
            self.open.insert(key.clone());
        }
        cx.notify();
    }

    /// Bring what hangs on the screen in line with it, once `outcome` patched
    /// it. An action and a refresh both end here, so both can move the focus.
    fn patched(&mut self, outcome: &ActionOutcome, cx: &mut Context<Self>) {
        if let Screen::Ready(Loaded { view, .. }) = &self.screen {
            apply::keep_open(&mut self.open, outcome, view);
        }
        self.sync_fields(cx);
        self.focus_next = apply::focus(outcome);
        self.sync_refreshes(cx);
    }

    /// Start the refreshes the screen asks for, and stop the ones it does
    /// not. When it asks for the same ones, their timers go on.
    fn sync_refreshes(&mut self, cx: &Context<Self>) {
        let wanted = match (&self.source, &self.screen) {
            (Source::Remote { .. }, Screen::Ready(Loaded { view, .. })) => apply::refreshes(view),
            _ => Vec::new(),
        };
        if wanted == self.refreshes.wanted {
            return;
        }
        let tasks = wanted
            .iter()
            .map(|(seconds, action)| {
                let every = Duration::from_secs(u64::from(*seconds));
                Self::refresh_loop(every, action.clone(), cx)
            })
            .collect();
        self.refreshes = Refreshes {
            wanted,
            _tasks: tasks,
            stale: false,
        };
    }

    /// Run `action` every `every`, one run at a time.
    fn refresh_loop(every: Duration, action: ActionRef, cx: &Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(every).await;
                let Ok(ready) = this.update(cx, |client, _| {
                    let sends = client.refresh_request(&action);
                    sends.map(|sends| (sends, (client.generation, client.actions)))
                }) else {
                    return;
                };
                let Some(((session, agent, request), started)) = ready else {
                    continue;
                };
                let result = cx
                    .background_executor()
                    .spawn(async move { send_action(&session, &agent, &request) })
                    .await;
                let shown = this.update(cx, |client, cx| {
                    let now = (client.generation, client.actions);
                    if refresh_fits(started, now, client.loading) {
                        client.refreshed(&action, result, cx);
                    }
                });
                if shown.is_err() {
                    return;
                }
            }
        })
    }

    /// What a refresh sends, or `None` while something the user asked for is
    /// in flight.
    fn refresh_request(
        &self,
        action: &ActionRef,
    ) -> Option<(Arc<Mutex<Session>>, ureq::Agent, Request)> {
        let Source::Remote { session, agent, .. } = &self.source else {
            return None;
        };
        if self.loading || self.acting || self.asking.is_some() {
            return None;
        }
        let request = self.screen.action_request(&lock(session), action).ok()?;
        Some((Arc::clone(session), agent.clone(), request))
    }

    /// Show what a refresh answered. A failure leaves the screen as it is and
    /// says so in the status bar: the next run may work, and nobody asked for
    /// this one.
    fn refreshed(
        &mut self,
        action: &ActionRef,
        result: Result<ActionOutcome, NetError>,
        cx: &mut Context<Self>,
    ) {
        let Screen::Ready(Loaded { view, .. }) = &mut self.screen else {
            return;
        };
        let answer = result.map_err(|err| err.to_string()).and_then(|outcome| {
            let mut patched = view.clone();
            match apply(&outcome, &mut patched) {
                Next::Refetch(reason) | Next::Refuse(reason) => Err(reason),
                next => Ok((outcome, patched, next)),
            }
        });
        match answer {
            Ok((outcome, patched, next)) => {
                *view = patched;
                self.refreshes.stale = false;
                self.patched(&outcome, cx);
                match next {
                    Next::Navigate(path) => {
                        self.arriving = outcome.message().map(str::to_owned);
                        self.load(path, cx);
                    }
                    Next::Resume(rest) => self.start(&rest, true, cx),
                    Next::Ask(question, rest) => {
                        self.asking = Some(Ask::new(question, rest, cx));
                    }
                    Next::Stay | Next::Refetch(_) | Next::Refuse(_) => {}
                }
            }
            Err(reason) => {
                // Once for a run of failures.
                if !self.refreshes.stale {
                    eprintln!("refresh {} failed: {reason}", action.name());
                }
                self.refreshes.stale = true;
            }
        }
        cx.notify();
    }

    /// Send `action`. `resumed` says it is the rest of one that stopped.
    fn start(&mut self, action: &ActionRef, resumed: bool, cx: &mut Context<Self>) {
        let (session, agent) = match &self.source {
            Source::File(_) => {
                eprintln!("action (offline, not sent): {}", action.name());
                self.notice = Some(Notice {
                    error: false,
                    text: format!("Offline: would run {}", action.name()),
                });
                cx.notify();
                return;
            }
            Source::Remote { session, agent, .. } => (Arc::clone(session), agent.clone()),
        };
        if self.loading || self.acting {
            eprintln!("busy, dropped: {}", action.name());
            return;
        }
        // The name alone: a field can hold a password.
        let label = action.name().to_owned();
        // Built now, on the UI thread: the action goes to the route of the
        // screen it was pressed on, whatever loads while it is in flight.
        let request = self.screen.action_request(&lock(&session), action);
        let request = match request {
            Ok(request) => request,
            Err(err) => {
                eprintln!("action {label} not sent: {err}");
                self.notice = Some(Notice {
                    error: true,
                    text: format!("{label} not sent: {err}"),
                });
                cx.notify();
                return;
            }
        };
        self.acting = true;
        self.actions += 1;
        let started = self.generation;
        let task = cx
            .background_executor()
            .spawn(async move { send_action(&session, &agent, &request) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let applied = this.update(cx, |client, cx| {
                client.action_done(&label, started, resumed, result, cx);
            });
            if applied.is_err() {
                eprintln!("the window closed before {label} finished");
            }
        })
        .detach();
        cx.notify();
    }

    fn action_done(
        &mut self,
        label: &str,
        started: u64,
        resumed: bool,
        result: Result<ActionOutcome, NetError>,
        cx: &mut Context<Self>,
    ) {
        self.acting = false;
        let outcome = match result {
            Ok(outcome) => outcome,
            Err(err) => {
                eprintln!("action {label} failed: {err}");
                self.notice = Some(Notice {
                    error: true,
                    text: format!("{label} failed: {err}"),
                });
                if resumed && !self.loading {
                    // The screen still says that work is under way.
                    self.keep_error = true;
                    self.load(self.path.clone(), cx);
                }
                cx.notify();
                return;
            }
        };
        if !fits(started, self.generation, self.loading) {
            // Another screen was asked for while the action ran. The outcome
            // patches the old one, so show the current screen fresh.
            if !self.loading {
                self.load(self.path.clone(), cx);
            }
            cx.notify();
            return;
        }
        let Screen::Ready(Loaded { view, .. }) = &mut self.screen else {
            // The screen failed while the action ran. Load it again.
            self.load(self.path.clone(), cx);
            return;
        };
        if matches!(self.notice, Some(Notice { error: true, .. })) {
            self.notice = None;
        }
        let next = apply(&outcome, view);
        self.patched(&outcome, cx);
        match next {
            Next::Stay => {}
            Next::Resume(rest) => self.start(&rest, true, cx),
            Next::Ask(question, rest) => self.asking = Some(Ask::new(question, rest, cx)),
            Next::Navigate(path) => {
                self.arriving = outcome.message().map(str::to_owned);
                self.load(path, cx);
            }
            Next::Refetch(reason) => {
                eprintln!("refetching {}: {reason}", self.path);
                self.load(self.path.clone(), cx);
            }
            Next::Refuse(reason) => {
                eprintln!("{label}: {reason}");
                self.notice = Some(Notice {
                    error: true,
                    text: format!("{label}: {reason}"),
                });
            }
        }
        cx.notify();
    }

    fn load(&mut self, path: String, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        self.loading = true;
        if !matches!(self.screen, Screen::Ready(_)) {
            self.screen = Screen::Loading;
            self.path.clone_from(&path);
        }
        let task = match &self.source {
            Source::Remote { session, agent, .. } => {
                let (session, agent) = (Arc::clone(session), agent.clone());
                let path = path.clone();
                cx.background_executor()
                    .spawn(async move { fetch_screen(&session, &agent, &path) })
            }
            Source::File(file) => {
                let file = file.clone();
                cx.background_executor().spawn(async move {
                    read_screen(&file).map(|view| Loaded {
                        view,
                        action_path: net::DEFAULT_ACTION_PATH.to_owned(),
                    })
                })
            }
        };
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let shown = this.update(cx, |client, cx| {
                client.loaded(generation, path, result, cx);
            });
            if shown.is_err() {
                eprintln!("the window closed before the screen loaded");
            }
        })
        .detach();
        cx.notify();
    }

    fn loaded(
        &mut self,
        generation: u64,
        path: String,
        result: Result<Loaded, String>,
        cx: &mut Context<Self>,
    ) {
        if generation != self.generation {
            return;
        }
        self.loading = false;
        let keep_error = std::mem::take(&mut self.keep_error);
        match (result, &self.screen) {
            (Ok(loaded), _) => {
                if self.path != path {
                    self.scroll.set_offset(Point::default());
                }
                self.path = path;
                self.arrived(keep_error);
                if !loaded.view.is_portable() {
                    eprintln!("{}: the screen holds web-only content", self.path);
                }
                self.screen = Screen::Ready(loaded);
                self.open.clear();
                self.refreshes.stale = false;
                self.sync_fields(cx);
                self.sync_refreshes(cx);
            }
            // A screen is on show: keep it, and say what failed above it.
            (Err(err), Screen::Ready(_)) => {
                eprintln!("{path}: {err}");
                self.notice = Some(Notice {
                    error: true,
                    // The action did run, so say that too.
                    text: self.arriving.take().map_or_else(
                        || format!("Could not open {path}: {err}"),
                        |said| format!("{said} Could not open {path}: {err}"),
                    ),
                });
            }
            (Err(err), _) => {
                eprintln!("{path}: {err}");
                self.path = path;
                self.screen = Screen::Failed(err);
            }
        }
        cx.notify();
    }

    /// Bring the line above the screen in line with a new one: what the last
    /// action left to say, or nothing. A client that reads a file keeps the
    /// line that says so.
    fn arrived(&mut self, keep_error: bool) {
        if let Some(text) = self.arriving.take() {
            self.notice = Some(Notice { error: false, text });
        } else if let Some(notice) = &self.notice {
            let stays = if notice.error {
                keep_error
            } else {
                matches!(self.source, Source::File(_))
            };
            if !stays {
                self.notice = None;
            }
        }
    }

    fn location(&self) -> String {
        match &self.source {
            Source::Remote { origin, .. } => format!("{origin}{}", self.path),
            Source::File(file) => file.display().to_string(),
        }
    }

    fn status_bar(&self) -> impl IntoElement {
        let t = &self.theme;
        div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(space(Space::Md)))
            .px(px(space(Space::Lg)))
            .py(px(space(Space::Sm)))
            .bg(rgb(t.surface))
            .border_b_1()
            .border_color(rgb(t.border))
            .text_size(px(t.font_sm))
            .text_color(rgb(t.text_muted))
            .child(div().truncate().child(self.location()))
            .when(self.loading || self.acting, |d| {
                d.child(div().flex_none().child("Working…"))
            })
            .when(self.refreshes.stale && !self.loading && !self.acting, |d| {
                d.child(
                    div()
                        .id("stale")
                        .role(Role::Status)
                        .flex_none()
                        .text_color(rgb(t.warning_text))
                        .child("Not updating. Trying again."),
                )
            })
    }

    fn notice(&self, cx: &Context<Self>) -> Option<impl IntoElement> {
        let t = &self.theme;
        let notice = self.notice.as_ref()?;
        let (bg, edge, fg) = if notice.error {
            (t.danger_light, t.danger, t.danger_hover)
        } else {
            (t.surface_muted, t.border, t.text)
        };
        Some(
            div()
                .id("notice")
                .role(if notice.error {
                    Role::Alert
                } else {
                    Role::Status
                })
                .flex()
                .flex_row()
                .items_center()
                .gap(px(space(Space::Md)))
                .px(px(space(Space::Md)))
                .py(px(space(Space::Sm)))
                .bg(rgb(bg))
                .border_1()
                .border_color(rgb(edge))
                .rounded(px(t.radius))
                .text_size(px(t.font_sm))
                .text_color(rgb(fg))
                .child(div().flex_1().min_w_0().child(notice.text.clone()))
                .child(
                    div()
                        .id("notice-dismiss")
                        .role(Role::Button)
                        .aria_label("Dismiss")
                        .focusable()
                        .tab_stop(true)
                        .flex_none()
                        .px(px(space(Space::Sm)))
                        .rounded(px(t.radius))
                        .cursor_pointer()
                        .hover(gpui::Styled::underline)
                        .child("Dismiss")
                        .on_click(cx.listener(|client, _: &ClickEvent, _, cx| {
                            client.notice = None;
                            cx.notify();
                        })),
                ),
        )
    }

    fn body(&self, cx: &Context<Self>) -> gpui::AnyElement {
        let t = &self.theme;
        match &self.screen {
            Screen::Loading => div()
                .flex()
                .justify_center()
                .py(px(space(Space::Xl) * 2.0))
                .text_size(px(t.font_md))
                .text_color(rgb(t.text_muted))
                .child(format!("Loading {}…", self.location()))
                .into_any_element(),
            Screen::Failed(err) => div()
                .flex()
                .flex_col()
                .gap(px(space(Space::Md)))
                .child(error_panel(
                    t,
                    "load-failed",
                    &format!("Could not load {}", self.location()),
                    err,
                ))
                .child(
                    div().flex().child(
                        div()
                            .id("retry")
                            .role(Role::Button)
                            .aria_label("Retry")
                            .focusable()
                            .tab_stop(true)
                            .px(px(space(Space::Md)))
                            .py(px(space(Space::Sm)))
                            .rounded(px(t.radius))
                            .border_1()
                            .border_color(rgb(t.control_border))
                            .bg(rgb(t.surface))
                            .text_size(px(t.font_sm))
                            .font_weight(FontWeight::MEDIUM)
                            .cursor_pointer()
                            .hover(|s| s.bg(rgb(t.surface_muted)))
                            .child("Retry")
                            .on_click(cx.listener(|client, _: &ClickEvent, _, cx| {
                                client.load(client.path.clone(), cx);
                            })),
                    ),
                )
                .into_any_element(),
            Screen::Ready(shown) => {
                let mut painter =
                    Painter::new(t, &self.fields, &self.open, self.choosing.as_ref(), cx)
                        .missing(self.missing.as_ref());
                if self.reveal {
                    painter = painter.revealing(&self.scroll);
                }
                painter.view(&shown.view, "0")
            }
        }
    }
}

impl Render for Client {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(slot) = self.focus_next.take().and_then(|key| self.fields.get(&key)) {
            let focus = slot.focus_handle(cx);
            window.focus(&focus, cx);
            self.reveal = true;
        }
        if let Some(ask) = &mut self.asking {
            ask.take_focus(window, cx);
        }
        let body = self.body(cx);
        self.reveal = false;
        let t = &self.theme;
        div()
            .id("root")
            .track_focus(&self.focus)
            .on_action(cx.listener(|client, _: &FocusNext, window, cx| {
                if let Some(ask) = &client.asking {
                    ask.next(window, cx);
                    return;
                }
                client.reveal = true;
                window.focus_next(cx);
            }))
            .on_action(cx.listener(|client, _: &FocusPrev, window, cx| {
                if let Some(ask) = &client.asking {
                    ask.next(window, cx);
                    return;
                }
                client.reveal = true;
                window.focus_prev(cx);
            }))
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(t.bg))
            .text_color(rgb(t.text))
            .when_some(t.font.clone(), Styled::font_family)
            .child(self.status_bar())
            .child(
                div()
                    .id("scroll")
                    .flex_1()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .child(
                        div().flex().flex_row().justify_center().child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(space(Space::Md)))
                                .w_full()
                                .max_w(px(self.column_px()))
                                .p(px(space(Space::Xl)))
                                .children(self.notice(cx))
                                .child(body),
                        ),
                    ),
            )
            .children(self.asking.as_ref().map(|ask| ask.view(t, cx)))
    }
}

/// Lock the session. A thread that panicked while holding it left the
/// cookie list whole (every write is one push, remove or assignment), so a
/// poisoned lock is used as is.
fn lock(session: &Mutex<Session>) -> MutexGuard<'_, Session> {
    session.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether an action's outcome may patch the screen shown now: no load has
/// started since the action did (`generation` is unchanged) and none is in
/// flight.
const fn fits(started: u64, generation: u64, loading: bool) -> bool {
    started == generation && !loading
}

/// Whether a refresh may patch the screen shown now. It fits as an action
/// does, and no action has started since. Both pairs are the generation, then
/// the count of actions.
const fn refresh_fits(started: (u64, u64), now: (u64, u64), loading: bool) -> bool {
    fits(started.0, now.0, loading) && started.1 == now.1
}

/// A screen, and where its actions post.
#[derive(Debug, PartialEq, Eq)]
struct Loaded {
    view: View,
    action_path: String,
}

/// GET the screen at `path`, decode it, and read the action path it names.
fn fetch_screen(
    session: &Mutex<Session>,
    agent: &ureq::Agent,
    path: &str,
) -> Result<Loaded, String> {
    let request = lock(session).screen(path).map_err(|e| e.to_string())?;
    let reply = net::send(agent, &request).map_err(|e| e.to_string())?;
    lock(session).absorb(reply.set_cookies.iter().map(String::as_str));
    let json = reply.json().map_err(|e| e.to_string())?;
    let action_path = reply.action_path().map_err(|e| e.to_string())?;
    let view = wire::decode_view(json, &Limits::default()).map_err(|e| e.to_string())?;
    Ok(Loaded { view, action_path })
}

/// Send an action's request, keep the cookies it sets, and decode the
/// outcome.
fn send_action(
    session: &Mutex<Session>,
    agent: &ureq::Agent,
    request: &Request,
) -> Result<ActionOutcome, NetError> {
    let reply = net::send(agent, request)?;
    lock(session).absorb(reply.set_cookies.iter().map(String::as_str));
    let json = reply.json()?;
    wire::decode_outcome(json, &Limits::default()).map_err(|e| NetError::Decode(e.to_string()))
}

/// Read a screen from a JSON file, bounded like a screen from the network.
fn read_screen(file: &std::path::Path) -> Result<View, String> {
    let limits = Limits::default();
    let size = std::fs::metadata(file)
        .map_err(|e| format!("{}: {e}", file.display()))?
        .len();
    if usize::try_from(size).map_or(true, |size| size > limits.max_bytes) {
        return Err(format!(
            "{}: {size} bytes is over the {} byte limit",
            file.display(),
            limits.max_bytes
        ));
    }
    let json = std::fs::read_to_string(file).map_err(|e| format!("{}: {e}", file.display()))?;
    wire::decode_view(&json, &limits).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_outcome_fits_only_the_screen_its_action_started_on() {
        assert!(fits(3, 3, false));
        assert!(!fits(3, 3, true), "a load is in flight");
        assert!(!fits(3, 4, false), "another screen loaded meanwhile");
        assert!(!fits(3, 4, true));
    }

    #[test]
    fn a_refresh_that_an_action_overtook_does_not_fit() {
        assert!(refresh_fits((3, 5), (3, 5), false));
        assert!(!refresh_fits((3, 5), (3, 6), false), "a button was pressed");
        assert!(!refresh_fits((3, 5), (4, 5), false), "another screen");
        assert!(!refresh_fits((3, 5), (3, 5), true), "a load is in flight");
    }

    #[test]
    fn a_redirect_is_not_followed_and_its_target_gets_nothing() {
        let (origin, server) = serve(vec![reply(
            "302 Found",
            "text/plain",
            "Location: http://127.0.0.1:1/steal\r\nSet-Cookie: autumn-csrf=tok-1; Path=/\r\n",
            "",
        )]);
        let session = Mutex::new(Session::new(origin));
        let agent = net::agent();
        let err = fetch_screen(&session, &agent, "/").expect_err("a 3xx is refused");
        assert!(err.contains("302"), "{err}");
        // Port 1 refuses connections: had the client followed the redirect,
        // the error would be a transport error, not the 302.
        assert!(!err.to_ascii_lowercase().contains("refused"), "{err}");
        assert_eq!(server.join().expect("server").len(), 1);
    }

    /// CI's smoke run draws this file too: the generated page as the server
    /// sends it to a native client.
    #[test]
    fn the_generated_fixture_decodes_as_a_screen() {
        let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/generated.json");
        let view = read_screen(&file).expect("the fixture decodes");
        assert!(view.is_portable(), "the generated screen draws natively");
        let key = autumn_view::Key::new("generated").expect("key");
        assert!(view.region(&key).is_some(), "the generated region is there");
    }

    #[test]
    fn an_action_goes_to_the_path_of_the_screen_on_show() {
        let (origin, _) = Origin::split("http://127.0.0.1:3000/").expect("url");
        let mut session = Session::new(origin);
        session.absorb(["autumn-csrf=tok"]);
        let action = ActionRef::new("task.toggle")
            .and_then(|a| a.with("id", "2"))
            .expect("valid");
        let ready = |action_path: &str| {
            Screen::Ready(Loaded {
                view: autumn_view::text("hi"),
                action_path: action_path.to_owned(),
            })
        };

        let request = ready("/generated/action")
            .action_request(&session, &action)
            .expect("a request");
        assert_eq!(request.url, "http://127.0.0.1:3000/generated/action");
        assert_eq!(request.header(net::CSRF_HEADER), Some("tok"));
        let request = ready(net::DEFAULT_ACTION_PATH)
            .action_request(&session, &action)
            .expect("a request");
        assert_eq!(request.url, "http://127.0.0.1:3000/_view/action");
        // Without a screen there is no button, and nowhere to post.
        assert!(Screen::Loading.action_request(&session, &action).is_err());
        assert!(
            Screen::Failed("down".into())
                .action_request(&session, &action)
                .is_err()
        );
    }

    #[test]
    fn a_screen_that_names_its_action_path_gets_its_actions_posted_there() {
        let screen = r#"{"kind":"region","key":"generated","child":{"kind":"text","text":"3 of 4 open","tone":"muted"}}"#;
        let root = r#"{"kind":"text","text":"Tasks","tone":"default"}"#;
        let outcome = r#"{"replaced":[{"key":"generated","view":{"kind":"text","text":"2 of 4 open","tone":"muted"}}],"effects":[]}"#;
        let (origin, server) = serve(vec![
            reply(
                "200 OK",
                "application/json",
                "Set-Cookie: autumn-csrf=tok-1; Path=/\r\nAutumn-View-Action: /generated/action\r\n",
                screen,
            ),
            reply("200 OK", "application/json", "", root),
            reply("200 OK", "application/json", "", outcome),
        ]);
        let session = Mutex::new(Session::new(origin));
        let agent = net::agent();
        let action = ActionRef::new("task.toggle")
            .and_then(|a| a.with("id", "2"))
            .expect("valid");

        let mut shown =
            Screen::Ready(fetch_screen(&session, &agent, "/generated").expect("screen"));
        // Pressed on /generated: the request is built now, as run_action does.
        let pressed = shown
            .action_request(&lock(&session), &action)
            .expect("a request");
        // Another screen, which names no path, loads while the action runs.
        shown = Screen::Ready(fetch_screen(&session, &agent, "/").expect("screen"));
        let next = shown
            .action_request(&lock(&session), &action)
            .expect("a request");
        assert!(next.url.ends_with("/_view/action"), "{}", next.url);
        send_action(&session, &agent, &pressed).expect("outcome");

        let requests = server.join().expect("server");
        let get = requests[0].to_ascii_lowercase();
        assert!(get.starts_with("get /generated http/1.1"), "{get}");
        assert!(
            requests[1]
                .to_ascii_lowercase()
                .starts_with("get / http/1.1")
        );
        let post = requests[2].to_ascii_lowercase();
        assert!(
            post.starts_with("post /generated/action http/1.1"),
            "{post}"
        );
        assert!(post.contains("x-csrf-token: tok-1"), "{post}");
    }

    #[test]
    fn a_screen_that_names_a_bad_action_path_does_not_load() {
        let screen = r#"{"kind":"text","text":"hi","tone":"default"}"#;
        let too_long = format!("/{}", "a".repeat(net::MAX_ACTION_PATH_LEN));
        let bad = [
            "http://evil.test/act".to_owned(),
            "//evil.test/act".to_owned(),
            "/a\\b".to_owned(),
            String::new(),
            too_long,
            "/a<b".to_owned(),
            "/generated/action#x".to_owned(),
        ];
        let mut replies: Vec<String> = bad
            .iter()
            .map(|value| {
                reply(
                    "200 OK",
                    "application/json",
                    &format!("autumn-view-action: {value}\r\n"),
                    screen,
                )
            })
            .collect();
        // Two values: the client guesses neither.
        replies.push(reply(
            "200 OK",
            "application/json",
            "autumn-view-action: /a\r\nautumn-view-action: /b\r\n",
            screen,
        ));
        let count = replies.len();
        let (origin, server) = serve(replies);
        let session = Mutex::new(Session::new(origin));
        let agent = net::agent();
        for value in bad.iter().map(String::as_str).chain(["/a, /b"]) {
            let err = fetch_screen(&session, &agent, "/").expect_err(value);
            assert!(err.contains("action path"), "{value:?}: {err}");
        }
        assert_eq!(server.join().expect("server").len(), count);
    }

    /// CI's smoke run draws this file, so the client's own decoder must
    /// accept it. The web server's tests keep it equal to the real screen.
    #[test]
    fn the_smoke_fixture_decodes_as_a_screen() {
        let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/screen.json");
        let view = read_screen(&file).expect("the fixture decodes");
        assert!(view.is_portable(), "the smoke screen draws natively");
        let key = autumn_view::Key::new("task-list").expect("key");
        assert!(view.region(&key).is_some(), "the task list region is there");
    }

    #[test]
    fn a_screen_file_decodes_and_a_bad_one_says_why() {
        let dir = std::env::temp_dir().join(format!("view-tasks-gpui-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");

        let good = dir.join("good.json");
        std::fs::write(&good, r#"{"kind":"text","text":"hi","tone":"muted"}"#).expect("write");
        assert_eq!(read_screen(&good), Ok(autumn_view::muted("hi")));

        let bad = dir.join("bad.json");
        std::fs::write(&bad, r#"{"kind":"marquee"}"#).expect("write");
        assert!(read_screen(&bad).expect_err("refused").contains("bad JSON"));

        let missing = dir.join("missing.json");
        assert!(read_screen(&missing).is_err());

        let big = dir.join("big.json");
        std::fs::write(&big, " ".repeat(Limits::default().max_bytes + 1)).expect("write");
        assert!(read_screen(&big).expect_err("refused").contains("over the"));

        std::fs::remove_dir_all(&dir).expect("cleanup");
    }

    /// A one-shot HTTP server on a free port. It answers each connection
    /// with the next of `replies` and closes it, and returns every request
    /// it read, head and body.
    fn serve(replies: Vec<String>) -> (Origin, std::thread::JoinHandle<Vec<String>>) {
        use std::io::{BufRead, BufReader, Read, Write};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let handle = std::thread::spawn(move || {
            let mut seen = Vec::new();
            for reply in replies {
                let (stream, _) = listener.accept().expect("accept");
                let mut reader = BufReader::new(stream);
                let mut head = String::new();
                let mut length = 0;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).expect("read");
                    if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        length = n.trim().parse().expect("length");
                    }
                    head.push_str(&line);
                    if line == "\r\n" {
                        break;
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).expect("body");
                seen.push(head + &String::from_utf8(body).expect("utf-8"));
                // A client that stops reading at its byte limit closes the
                // socket before a long reply is written. That is not a
                // failure of the test.
                if let Err(err) = reader.get_mut().write_all(reply.as_bytes()) {
                    eprintln!("the client closed early: {err}");
                }
            }
            seen
        });
        let (origin, _) = Origin::split(&format!("http://127.0.0.1:{port}/")).expect("url");
        (origin, handle)
    }

    fn reply(status: &str, content_type: &str, extra: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\n{extra}\
             Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    #[test]
    fn a_screen_then_an_action_round_trip_over_http_with_the_csrf_token() {
        let screen = r#"{"kind":"region","key":"count","child":{"kind":"text","text":"2 open","tone":"default"}}"#;
        let outcome = r#"{"replaced":[{"key":"count","view":{"kind":"text","text":"1 open","tone":"default"}}],"effects":[]}"#;
        let (origin, server) = serve(vec![
            reply(
                "200 OK",
                "application/json",
                "Set-Cookie: autumn-csrf=tok-1; Path=/; SameSite=Lax; HttpOnly\r\n",
                screen,
            ),
            reply("200 OK", "application/json; charset=utf-8", "", outcome),
        ]);
        let session = Mutex::new(Session::new(origin));
        let agent = net::agent();

        let loaded = fetch_screen(&session, &agent, "/").expect("screen");
        assert_eq!(lock(&session).csrf_token(), Some("tok-1"));
        // The screen names no action path, so its actions go to the default.
        assert_eq!(loaded.action_path, autumn_view::DEFAULT_ACTION_PATH);
        let shown = Screen::Ready(loaded);

        let action = ActionRef::new("task.toggle")
            .and_then(|a| a.with("id", "2"))
            .expect("valid");
        let request = shown
            .action_request(&lock(&session), &action)
            .expect("a request");
        let outcome = send_action(&session, &agent, &request).expect("outcome");
        let Screen::Ready(Loaded { mut view, .. }) = shown else {
            panic!("a screen is on show");
        };
        assert_eq!(apply(&outcome, &mut view), Next::Stay);
        assert_eq!(
            view,
            autumn_view::region(
                autumn_view::Key::new("count").expect("key"),
                autumn_view::text("1 open")
            )
        );

        let requests = server.join().expect("server");
        let get = requests[0].to_ascii_lowercase();
        assert!(get.starts_with("get / http/1.1"), "{get}");
        assert!(get.contains("accept: application/json"), "{get}");
        assert!(!get.contains("x-csrf-token"), "{get}");
        let post = requests[1].to_ascii_lowercase();
        assert!(post.starts_with("post /_view/action http/1.1"), "{post}");
        assert!(post.contains("content-type: application/json"), "{post}");
        assert!(post.contains("cookie: autumn-csrf=tok-1"), "{post}");
        assert!(post.contains("x-csrf-token: tok-1"), "{post}");
        assert!(
            requests[1].ends_with(r#"{"name":"task.toggle","fields":[["id","2"]]}"#),
            "{}",
            requests[1]
        );
    }

    #[test]
    fn a_refused_action_a_web_page_and_a_bad_tree_are_errors() {
        let (origin, server) = serve(vec![
            reply("403 Forbidden", "text/plain", "", "CSRF token missing"),
            reply("200 OK", "text/html", "", "<!doctype html>"),
            reply("200 OK", "application/json", "", r#"{"kind":"marquee"}"#),
        ]);
        let session = Mutex::new(Session::new(origin));
        let agent = net::agent();
        let action = ActionRef::new("task.add").expect("valid");
        let request = lock(&session)
            .action(autumn_view::DEFAULT_ACTION_PATH, &action)
            .expect("a request");

        assert_eq!(
            send_action(&session, &agent, &request),
            Err(NetError::Status {
                code: 403,
                body: "CSRF token missing".into()
            })
        );
        assert_eq!(
            fetch_screen(&session, &agent, "/").map(|l| l.view),
            Err(NetError::NotJson("text/html".into()).to_string())
        );
        let bad = fetch_screen(&session, &agent, "/").expect_err("refused");
        assert!(bad.contains("bad JSON"), "{bad}");
        assert_eq!(server.join().expect("server").len(), 3);
    }

    #[test]
    fn a_body_over_the_byte_limit_is_refused() {
        let big = " ".repeat(Limits::default().max_bytes + 1);
        let (origin, server) = serve(vec![reply("200 OK", "application/json", "", &big)]);
        let session = Mutex::new(Session::new(origin));
        let err = fetch_screen(&session, &net::agent(), "/").expect_err("refused");
        assert!(err.starts_with("request failed"), "{err}");
        server.join().expect("server");
    }

    #[test]
    fn a_server_that_is_not_there_is_a_transport_error() {
        // Bind, then drop, so the port is free and nothing listens on it.
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|l| l.local_addr())
            .expect("free port")
            .port();
        let (origin, _) = Origin::split(&format!("http://127.0.0.1:{port}/")).expect("url");
        let err = fetch_screen(&Mutex::new(Session::new(origin)), &net::agent(), "/")
            .expect_err("refused");
        assert!(err.starts_with("request failed"), "{err}");
    }
}
