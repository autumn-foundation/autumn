//! The admin panel's Jobs page, ported to a `View`.
//!
//! The original is `jobs_page` in autumn-admin-plugin, written in maud. This
//! one reads the same [`JobAdminSnapshot`] from the same
//! [`JobAdminBackend`], so it shows what ADR 0060 needs to know: how much of a
//! real screen a `View` can say. [`page`] is the port. [`SampleJobs`] is a
//! backend with fixed jobs, so every client draws the same data.

use std::collections::BTreeSet;
use std::sync::{Mutex, PoisonError};

use autumn_view::{
    ActionError, ActionOutcome, ActionRef, Key, KeyError, Level, Space, TableRow, Variant, View,
    button, card, details, heading, link, muted, refresh, region, row, stack, stat, strong, table,
    table_row, text, warning,
};
use autumn_web::error::AutumnError;
use autumn_web::job::{
    JobAdminBackend, JobAdminFuture, JobAdminPage, JobAdminQuery, JobAdminRecord, JobAdminSnapshot,
    JobAdminStatus, JobId, JobScheduleSummary,
};

/// Where the page is served.
pub const PATH: &str = "/jobs";
/// Where its buttons post.
pub const ACTION_PATH: &str = "/jobs/action";

/// How often the counters are read again, in seconds.
const REFRESH_SECONDS: u16 = 2;
/// The most of an error a row shows before the reader opens it.
const ERROR_CHARS: usize = 80;
/// The columns of every job table.
const COLUMNS: [&str; 9] = [
    "Job",
    "Enqueued At",
    "Started At",
    "Finished At",
    "Attempts",
    "Principal",
    "Correlation",
    "Last Error",
    "Actions",
];

/// What the page asks for: a press of a button, or its own refresh.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobAction {
    /// Run a failed job again.
    Retry(JobId),
    /// Drop a failed job.
    Discard(JobId),
    /// Drop a job that has not started.
    Cancel(JobId),
    /// Read the counters again.
    Counters,
}

impl JobAction {
    const fn parts(&self) -> (&'static str, Option<&JobId>) {
        match self {
            Self::Retry(id) => ("job.retry", Some(id)),
            Self::Discard(id) => ("job.discard", Some(id)),
            Self::Cancel(id) => ("job.cancel", Some(id)),
            Self::Counters => ("job.counters", None),
        }
    }

    /// The lists the action changes: where the job was, and where it goes.
    const fn changes(&self) -> &'static [List] {
        match self {
            Self::Retry(_) => &[List::Enqueued, List::Failed],
            Self::Discard(_) => &[List::Failed],
            Self::Cancel(_) => &[List::Enqueued, List::Scheduled],
            Self::Counters => &[],
        }
    }

    /// What the page says once it is done. A refresh says nothing.
    fn done(&self) -> Option<String> {
        match self {
            Self::Retry(id) => Some(format!("Retried job {id}.")),
            Self::Discard(id) => Some(format!("Discarded job {id}.")),
            Self::Cancel(id) => Some(format!("Canceled job {id}.")),
            Self::Counters => None,
        }
    }

    /// The action as a button carries it.
    ///
    /// # Errors
    ///
    /// [`KeyError`] when the job id is too long for an action field.
    fn encode(&self) -> Result<ActionRef, KeyError> {
        let (name, id) = self.parts();
        let action = ActionRef::new(name)?;
        match id {
            Some(id) => action.with("id", id.as_str()),
            None => Ok(action),
        }
    }

    /// Read a posted action.
    ///
    /// # Errors
    ///
    /// [`ActionError`] when the page has no such action, or it has no id.
    pub fn decode(action: &ActionRef) -> Result<Self, ActionError> {
        let id = || ActionError::parse_field::<String>(action, "id").map(JobId::new);
        match action.name() {
            "job.retry" => Ok(Self::Retry(id()?)),
            "job.discard" => Ok(Self::Discard(id()?)),
            "job.cancel" => Ok(Self::Cancel(id()?)),
            "job.counters" => Ok(Self::Counters),
            _ => Err(ActionError::unknown(action)),
        }
    }

    /// Run the action on `backend`.
    ///
    /// # Errors
    ///
    /// What the backend answers, such as a job that is gone.
    pub async fn run(&self, backend: &dyn JobAdminBackend) -> Result<(), AutumnError> {
        match self {
            Self::Retry(id) => backend.retry(id).await,
            Self::Discard(id) => backend.discard(id).await,
            Self::Cancel(id) => backend.cancel(id).await,
            Self::Counters => Ok(()),
        }
    }
}

/// The five job lists, each in its own region.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum List {
    Enqueued,
    Scheduled,
    Running,
    Completed,
    Failed,
}

impl List {
    const ALL: [Self; 5] = [
        Self::Enqueued,
        Self::Scheduled,
        Self::Running,
        Self::Completed,
        Self::Failed,
    ];

    const fn key(self) -> &'static str {
        match self {
            Self::Enqueued => "enqueued",
            Self::Scheduled => "scheduled",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
        }
    }

    const fn title(self) -> &'static str {
        match self {
            Self::Enqueued => "Enqueued",
            Self::Scheduled => "Scheduled",
            Self::Running => "Running",
            Self::Completed => "Completed (last 24h)",
            Self::Failed => "Failed (last 7d)",
        }
    }

    const fn description(self) -> &'static str {
        match self {
            Self::Enqueued => {
                "Work waiting for a worker, including jobs waiting on a concurrency slot."
            }
            Self::Scheduled => {
                "Delayed one-shot jobs waiting for their due time. Cancel before they run."
            }
            Self::Running => "Work currently executing in this runtime.",
            Self::Completed => "Recently completed work retained by the bounded dashboard history.",
            Self::Failed => "Terminal failures available for retry or discard.",
        }
    }

    const fn page(self, jobs: &JobAdminSnapshot) -> &JobAdminPage {
        match self {
            Self::Enqueued => &jobs.enqueued,
            Self::Scheduled => &jobs.scheduled,
            Self::Running => &jobs.running,
            Self::Completed => &jobs.completed,
            Self::Failed => &jobs.failed,
        }
    }
}

/// The Jobs page.
///
/// # Errors
///
/// [`KeyError`] when a job id is too long for an action field.
pub fn page(jobs: &JobAdminSnapshot) -> Result<View, KeyError> {
    let mut sections = vec![
        row(Space::Sm, [link("Admin", "/"), muted("›"), text("Jobs")]),
        heading(Level::H1, "Jobs"),
        region(Key::new("notice")?, stack(Space::None, [])),
        region(Key::new("counters")?, counters(jobs)),
        refresh(REFRESH_SECONDS, JobAction::Counters.encode()?),
    ];
    for list in List::ALL {
        sections.push(region(Key::new(list.key())?, list_card(list, jobs)?));
    }
    sections.push(schedules(&jobs.schedules)?);
    sections.push(muted(format!(
        "Default backend history is bounded to {} lifecycle entries; counter refreshes use \
         bounded in-memory reads.",
        jobs.bounded_history_limit
    )));
    Ok(stack(Space::Lg, sections))
}

/// What `action` changed: a notice, the counters, and the lists it moved a
/// job between. A refresh changes the counters alone.
///
/// # Errors
///
/// As [`page`].
pub fn outcome(action: &JobAction, jobs: &JobAdminSnapshot) -> Result<ActionOutcome, KeyError> {
    let mut outcome = ActionOutcome::new();
    if let Some(done) = action.done() {
        outcome = outcome.replace(Key::new("notice")?, text(done));
    }
    outcome = outcome.replace(Key::new("counters")?, counters(jobs));
    for &list in action.changes() {
        outcome = outcome.replace(Key::new(list.key())?, list_card(list, jobs)?);
    }
    Ok(outcome)
}

fn counters(jobs: &JobAdminSnapshot) -> View {
    row(
        Space::Md,
        [
            stat("Enqueued", jobs.enqueued.total.to_string()),
            stat("Scheduled", jobs.scheduled.total.to_string()),
            stat("Running", jobs.running.total.to_string()),
            stat("Completed 24h", jobs.completed.total.to_string()),
            stat("Failed 7d", jobs.failed.total.to_string()),
        ],
    )
}

fn list_card(list: List, jobs: &JobAdminSnapshot) -> Result<View, KeyError> {
    let page = list.page(jobs);
    let rows: Result<Vec<TableRow>, KeyError> =
        page.records.iter().enumerate().map(job_row).collect();
    let mut card = card()
        .title(list.title())
        .note(format!("{} total", page.total))
        .child(muted(list.description()))
        .child(table(Key::new(list.key())?, COLUMNS, rows?, "No jobs."));
    if page.total_pages() > 1 {
        card = card.footer(pager(list, page));
    }
    Ok(card.into())
}

/// One job. The row is keyed by position: a job id is the backend's own text,
/// and need not be a valid [`Key`].
fn job_row((position, job): (usize, &JobAdminRecord)) -> Result<TableRow, KeyError> {
    let principal = job
        .principal_id
        .as_ref()
        .map(autumn_web::auth::PrincipalId::as_str);
    Ok(table_row(
        Key::new(position.to_string())?,
        [
            job_name(job),
            optional(job.enqueued_at.as_deref()),
            optional(job.started_at.as_deref()),
            optional(job.finished_at.as_deref()),
            text(format!("{}/{}", job.attempt, job.max_attempts)),
            optional(principal),
            optional(job.correlation_id.as_deref()),
            error(position, job)?,
            actions(job)?,
        ],
    ))
}

/// The job's name over its state.
fn job_name(job: &JobAdminRecord) -> View {
    let mut state = format!("{} · queue {} · {}", job.status.label(), job.queue, job.id);
    if let Some(due) = &job.scheduled_for {
        state.push_str(" · due ");
        state.push_str(due);
    }
    let mut lines = vec![strong(&job.name)];
    if job.blocked_on_concurrency {
        lines.push(warning("waiting on a concurrency slot"));
    }
    lines.push(muted(state));
    stack(Space::Xs, lines)
}

/// The job's last error. A failed job's long one opens to all of it.
fn error(position: usize, job: &JobAdminRecord) -> Result<View, KeyError> {
    let full = job.last_error.as_deref().unwrap_or_default().trim();
    let short = shorten(full);
    if job.status != JobAdminStatus::Failed || short == full {
        return Ok(optional(Some(&short)));
    }
    Ok(details(
        Key::new(format!("error-{position}"))?,
        short,
        text(full),
    ))
}

fn actions(job: &JobAdminRecord) -> Result<View, KeyError> {
    let id = || job.id.clone();
    // Every row has the same labels, so each button also names its job.
    let about = format!("{} {}", job.name, job.id);
    let offer = |label: &str, variant, action: &JobAction| -> Result<View, KeyError> {
        Ok(button(label, action.encode()?)
            .about(&about)
            .variant(variant)
            .into())
    };
    Ok(match job.status {
        JobAdminStatus::Failed => row(
            Space::Xs,
            [
                offer("Retry", Variant::Primary, &JobAction::Retry(id()))?,
                offer("Discard", Variant::Destructive, &JobAction::Discard(id()))?,
            ],
        ),
        JobAdminStatus::Enqueued | JobAdminStatus::Scheduled => {
            offer("Cancel", Variant::Destructive, &JobAction::Cancel(id()))?
        }
        _ => muted("—"),
    })
}

fn pager(list: List, page: &JobAdminPage) -> View {
    let to = |label: &str, number: u64| {
        link(
            label,
            format!(
                "{PATH}?{}_page={number}&per_page={}",
                list.key(),
                page.per_page
            ),
        )
    };
    let mut parts = vec![muted(format!(
        "Page {} of {}",
        page.page,
        page.total_pages()
    ))];
    if page.page > 1 {
        parts.push(to("Previous", page.page - 1));
    }
    let mut previous = 0;
    for number in shown_pages(page.page, page.total_pages()) {
        if number > previous + 1 {
            parts.push(muted("…"));
        }
        parts.push(if number == page.page {
            strong(number.to_string())
        } else {
            to(&number.to_string(), number)
        });
        previous = number;
    }
    if page.page < page.total_pages() {
        parts.push(to("Next", page.page + 1));
    }
    row(Space::Md, parts)
}

/// The pages a pager names: the first, the last, and those next to `page`.
fn shown_pages(page: u64, total: u64) -> BTreeSet<u64> {
    let near = page.saturating_sub(1)..=page.saturating_add(1);
    near.chain([1, total])
        .filter(|number| (1..=total).contains(number))
        .collect()
}

fn schedules(schedules: &[JobScheduleSummary]) -> Result<View, KeyError> {
    let rows: Result<Vec<TableRow>, KeyError> = schedules
        .iter()
        .enumerate()
        .map(|(position, schedule)| {
            Ok(table_row(
                Key::new(position.to_string())?,
                [
                    text(&schedule.name),
                    text(&schedule.schedule),
                    optional(schedule.next_run_at.as_deref()),
                    optional(schedule.last_run_status.as_deref()),
                ],
            ))
        })
        .collect();
    Ok(card()
        .title("Recurring Schedules")
        .child(table(
            Key::new("schedules")?,
            ["Name", "Schedule", "Next Run At", "Last Run Status"],
            rows?,
            "No scheduled tasks registered.",
        ))
        .into())
}

fn optional(value: Option<&str>) -> View {
    value
        .filter(|value| !value.is_empty())
        .map_or_else(|| muted("—"), text)
}

/// The first line of `error`, which starts with no space, cut at [`ERROR_CHARS`].
fn shorten(error: &str) -> String {
    let line = error.lines().next().unwrap_or_default();
    match line.char_indices().nth(ERROR_CHARS) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None if line.len() < error.len() => format!("{line}…"),
        None => error.to_owned(),
    }
}

/// A job backend with fixed jobs, held in memory.
#[derive(Debug)]
pub struct SampleJobs(Mutex<Vec<JobAdminRecord>>);

impl Default for SampleJobs {
    fn default() -> Self {
        Self(Mutex::new(sample()))
    }
}

impl SampleJobs {
    /// Move the job `id` from one of `from` to `to`.
    fn change(
        &self,
        id: &JobId,
        from: &[JobAdminStatus],
        to: JobAdminStatus,
    ) -> Result<(), AutumnError> {
        let mut jobs = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(job) = jobs.iter_mut().find(|job| job.id == *id) else {
            return Err(AutumnError::not_found_msg(format!("job '{id}' not found")));
        };
        if !from.contains(&job.status) {
            return Err(AutumnError::bad_request_msg(format!(
                "a job that is {} cannot be {}",
                job.status.label(),
                to.label()
            )));
        }
        job.status = to;
        if to == JobAdminStatus::Enqueued {
            job.attempt = 0;
            job.started_at = None;
            job.finished_at = None;
            job.last_error = None;
        }
        drop(jobs);
        Ok(())
    }
}

impl JobAdminBackend for SampleJobs {
    fn snapshot(&self, query: JobAdminQuery) -> JobAdminFuture<'_, JobAdminSnapshot> {
        let jobs = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let list = |status, number: u64| {
            let all: Vec<_> = jobs.iter().filter(|job| job.status == status).collect();
            let skip = number.saturating_sub(1).saturating_mul(query.per_page);
            let records = all
                .iter()
                .skip(usize::try_from(skip).unwrap_or(usize::MAX))
                .take(usize::try_from(query.per_page).unwrap_or(usize::MAX))
                .map(|job| (*job).clone())
                .collect();
            let total = u64::try_from(all.len()).unwrap_or(u64::MAX);
            JobAdminPage::new(records, total, number, query.per_page)
        };
        let mut snapshot = JobAdminSnapshot::empty();
        snapshot.enqueued = list(JobAdminStatus::Enqueued, query.enqueued_page);
        snapshot.scheduled = list(JobAdminStatus::Scheduled, query.scheduled_page);
        snapshot.running = list(JobAdminStatus::Running, query.running_page);
        snapshot.completed = list(JobAdminStatus::Completed, query.completed_page);
        snapshot.failed = list(JobAdminStatus::Failed, query.failed_page);
        snapshot.schedules = vec![JobScheduleSummary {
            name: "cleanup".into(),
            schedule: "every 60s".into(),
            next_run_at: Some("2026-05-08T12:00:00Z".into()),
            last_run_status: None,
        }];
        drop(jobs);
        Box::pin(async move { Ok(snapshot) })
    }

    fn retry(&self, id: &JobId) -> JobAdminFuture<'_, ()> {
        let done = self.change(id, &[JobAdminStatus::Failed], JobAdminStatus::Enqueued);
        Box::pin(async move { done })
    }

    fn discard(&self, id: &JobId) -> JobAdminFuture<'_, ()> {
        let done = self.change(id, &[JobAdminStatus::Failed], JobAdminStatus::Discarded);
        Box::pin(async move { done })
    }

    fn cancel(&self, id: &JobId) -> JobAdminFuture<'_, ()> {
        let done = self.change(
            id,
            &[JobAdminStatus::Enqueued, JobAdminStatus::Scheduled],
            JobAdminStatus::Canceled,
        );
        Box::pin(async move { done })
    }
}

/// The jobs [`SampleJobs`] starts with: some in every list, and enough failed
/// ones for a second page of five.
#[must_use]
pub fn sample() -> Vec<JobAdminRecord> {
    let job = |id: &str, name: &str, status| JobAdminRecord {
        id: JobId::new(id),
        name: name.into(),
        queue: "default".into(),
        status,
        enqueued_at: Some("2026-05-08 11:58".into()),
        max_attempts: 5,
        ..JobAdminRecord::default()
    };
    let mut jobs = vec![
        JobAdminRecord {
            blocked_on_concurrency: true,
            ..job("job-1", "send_invoice", JobAdminStatus::Enqueued)
        },
        JobAdminRecord {
            scheduled_for: Some("2026-05-08 13:00".into()),
            ..job("job-2", "trial_reminder", JobAdminStatus::Scheduled)
        },
        JobAdminRecord {
            started_at: Some("2026-05-08 11:59".into()),
            attempt: 1,
            principal_id: Some("ada".into()),
            correlation_id: Some("req-77".into()),
            ..job("job-3", "export_orders", JobAdminStatus::Running)
        },
        JobAdminRecord {
            started_at: Some("2026-05-08 11:58".into()),
            finished_at: Some("2026-05-08 11:59".into()),
            attempt: 1,
            ..job("job-4", "resize_image", JobAdminStatus::Completed)
        },
    ];
    jobs.extend((5..12).map(|n| {
        JobAdminRecord {
        started_at: Some("2026-05-08 11:40".into()),
        finished_at: Some("2026-05-08 11:41".into()),
        attempt: 5,
        last_error: Some(
            "connection refused: the mail relay at relay.internal:587 did not answer in 30 seconds"
                .into(),
        ),
        ..job(&format!("job-{n}"), "send_mail", JobAdminStatus::Failed)
    }
    }));
    jobs
}

#[cfg(test)]
mod tests {
    use autumn_view::headless::Screen;

    use super::*;

    async fn read(backend: &SampleJobs) -> JobAdminSnapshot {
        backend
            .snapshot(JobAdminQuery {
                per_page: 5,
                ..JobAdminQuery::default()
            })
            .await
            .expect("reads")
    }

    #[tokio::test]
    async fn the_page_shows_every_list_and_needs_no_raw_markup() {
        let view = page(&read(&SampleJobs::default()).await).expect("builds");
        assert!(view.is_portable());
        let screen = Screen::new(view).expect("valid");
        for shown in [
            "Failed (last 7d)",
            "waiting on a concurrency slot",
            "due 2026-05-08 13:00",
            "Page 1 of 2",
            "req-77",
            "cleanup",
        ] {
            screen.assert_visible(shown);
        }
        screen.assert_absent("No jobs.");
    }

    #[tokio::test]
    async fn a_retry_moves_the_job_and_updates_both_lists_and_the_counters() {
        let backend = SampleJobs::default();
        let mut screen = Screen::new(page(&read(&backend).await).expect("builds")).expect("valid");

        let pressed = screen.click("Retry: send_mail job-5");
        let action = JobAction::decode(&pressed).expect("decodes");
        assert_eq!(action, JobAction::Retry(JobId::new("job-5")));
        action.run(&backend).await.expect("runs");
        let outcome = outcome(&action, &read(&backend).await).expect("builds");
        screen.apply(&outcome).expect("applies");

        screen.assert_visible("Retried job job-5.");
        screen.assert_visible("enqueued · queue default · job-5");
        screen.assert_absent("failed · queue default · job-5");
        let texts = screen.texts();
        let enqueued = texts
            .iter()
            .position(|text| *text == "Enqueued")
            .expect("a counter");
        assert_eq!(texts[enqueued + 1], "2");

        let again = action.run(&backend).await.expect_err("already retried");
        assert_eq!(again.status(), 400);
    }

    #[tokio::test]
    async fn a_refresh_reads_the_counters_and_leaves_the_rest_alone() {
        let backend = SampleJobs::default();
        let mut screen = Screen::new(page(&read(&backend).await).expect("builds")).expect("valid");
        let discard = JobAction::Discard(JobId::new("job-5"));
        discard.run(&backend).await.expect("runs");

        let posted = screen.refreshes()[0].clone();
        let action = JobAction::decode(&posted).expect("decodes");
        assert_eq!(action, JobAction::Counters);
        action.run(&backend).await.expect("runs");
        let outcome = outcome(&action, &read(&backend).await).expect("builds");
        let keys: Vec<&str> = outcome.replaced.iter().map(|r| r.key.as_str()).collect();
        assert_eq!(keys, ["counters"]);
        screen.apply(&outcome).expect("applies");
        let texts = screen.texts();
        let failed = texts.iter().position(|text| *text == "Failed 7d");
        assert_eq!(texts[failed.expect("a counter") + 1], "6");
        assert_eq!(screen.refreshes().len(), 1, "it runs again");
    }

    #[test]
    fn a_long_or_many_line_error_opens_and_a_short_one_does_not() {
        let job = |status, error: &str| JobAdminRecord {
            status,
            last_error: Some(error.to_owned()),
            ..JobAdminRecord::default()
        };
        let long = "x".repeat(ERROR_CHARS + 1);
        for error_text in [long.as_str(), "panicked\n at main.rs:1"] {
            let view = error(3, &job(JobAdminStatus::Failed, error_text)).expect("builds");
            assert_eq!(view.check(), Ok(()));
            let View::Details { summary, child, .. } = view else {
                panic!("{error_text:?} does not open");
            };
            assert!(summary.ends_with('…'), "{summary}");
            assert_eq!(*child, text(error_text));
        }
        let shown = |status, error_text| error(3, &job(status, error_text)).expect("builds");
        assert_eq!(shown(JobAdminStatus::Failed, "refused"), text("refused"));
        assert_eq!(shown(JobAdminStatus::Failed, " \n "), muted("—"));
        assert!(matches!(
            shown(JobAdminStatus::Running, &long),
            View::Text { .. }
        ));
    }

    #[test]
    fn a_pager_names_the_pages_around_this_one_and_both_ends() {
        let pages = |page, total| shown_pages(page, total).into_iter().collect::<Vec<_>>();
        assert_eq!(pages(1, 2), [1, 2]);
        assert_eq!(pages(5, 9), [1, 4, 5, 6, 9]);
        assert_eq!(pages(9, 9), [1, 8, 9]);
        assert_eq!(pages(12, 9), [1, 9], "past the end");
    }

    #[test]
    fn an_action_round_trips_and_an_unknown_one_is_refused() {
        for action in [
            JobAction::Retry(JobId::new("autumn:job:7f")),
            JobAction::Discard(JobId::new("9")),
            JobAction::Cancel(JobId::new("9")),
            JobAction::Counters,
        ] {
            let sent = action.encode().expect("encodes");
            assert_eq!(JobAction::decode(&sent), Ok(action));
        }
        let unknown = ActionRef::new("job.drain").expect("a name");
        assert!(JobAction::decode(&unknown).is_err());
        let no_id = ActionRef::new("job.retry").expect("a name");
        assert!(JobAction::decode(&no_id).is_err());
    }
}
