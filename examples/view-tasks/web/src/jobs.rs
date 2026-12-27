//! The admin panel's Jobs page, ported to a `View`.
//!
//! The original is `jobs_page` in autumn-admin-plugin, written in maud. This
//! one reads the same [`JobAdminSnapshot`] from the same
//! [`JobAdminBackend`], so it shows what ADR 0060 needs to know: how much of a
//! real screen a `View` can say. [`page`] is the port. [`SampleJobs`] is a
//! backend with fixed jobs, so every client draws the same data.

use std::sync::{Mutex, PoisonError};

use autumn_view::{
    ActionError, ActionOutcome, ActionRef, Key, KeyError, Level, Space, TableRow, Variant, View,
    button, card, heading, link, muted, region, row, stack, stat, table, table_row, text,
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

/// The longest error a row shows.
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

/// What a button on the page asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobAction {
    /// Run a failed job again.
    Retry(JobId),
    /// Drop a failed job.
    Discard(JobId),
    /// Drop a job that has not started.
    Cancel(JobId),
}

impl JobAction {
    const fn parts(&self) -> (&'static str, &JobId) {
        match self {
            Self::Retry(id) => ("job.retry", id),
            Self::Discard(id) => ("job.discard", id),
            Self::Cancel(id) => ("job.cancel", id),
        }
    }

    /// The lists the action changes: where the job was, and where it goes.
    const fn changes(&self) -> &'static [List] {
        match self {
            Self::Retry(_) => &[List::Enqueued, List::Failed],
            Self::Discard(_) => &[List::Failed],
            Self::Cancel(_) => &[List::Enqueued, List::Scheduled],
        }
    }

    fn done(&self) -> String {
        match self {
            Self::Retry(id) => format!("Retried job {id}."),
            Self::Discard(id) => format!("Discarded job {id}."),
            Self::Cancel(id) => format!("Canceled job {id}."),
        }
    }

    /// The action as a button carries it.
    ///
    /// # Errors
    ///
    /// [`KeyError`] when the job id is too long for an action field.
    fn encode(&self) -> Result<ActionRef, KeyError> {
        let (name, id) = self.parts();
        ActionRef::new(name)?.with("id", id.as_str())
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
/// job between.
///
/// # Errors
///
/// As [`page`].
pub fn outcome(action: &JobAction, jobs: &JobAdminSnapshot) -> Result<ActionOutcome, KeyError> {
    let mut outcome = ActionOutcome::new()
        .replace(Key::new("notice")?, text(action.done()))
        .replace(Key::new("counters")?, counters(jobs));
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
        .child(muted(format!(
            "{} total. {}",
            page.total,
            list.description()
        )))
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
            stack(Space::Xs, [text(&job.name), muted(details(job))]),
            optional(job.enqueued_at.as_deref()),
            optional(job.started_at.as_deref()),
            optional(job.finished_at.as_deref()),
            text(format!("{}/{}", job.attempt, job.max_attempts)),
            optional(principal),
            optional(job.correlation_id.as_deref()),
            optional(job.last_error.as_deref().map(shorten).as_deref()),
            actions(job)?,
        ],
    ))
}

fn details(job: &JobAdminRecord) -> String {
    let mut parts = vec![job.status.label().to_owned()];
    if job.blocked_on_concurrency {
        parts.push("waiting on a concurrency slot".to_owned());
    }
    parts.push(format!("queue {}", job.queue));
    parts.push(job.id.to_string());
    if let Some(due) = &job.scheduled_for {
        parts.push(format!("due {due}"));
    }
    parts.join(" · ")
}

fn actions(job: &JobAdminRecord) -> Result<View, KeyError> {
    let id = || job.id.clone();
    let offer = |label: &str, variant, action: &JobAction| -> Result<View, KeyError> {
        Ok(button(label, action.encode()?).variant(variant).into())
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
    if page.page < page.total_pages() {
        parts.push(to("Next", page.page + 1));
    }
    row(Space::Md, parts)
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

fn shorten(error: &str) -> String {
    match error.char_indices().nth(ERROR_CHARS) {
        Some((end, _)) => format!("{}…", &error[..end]),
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

        // Every failed row has a "Retry", so find the first by what it runs.
        let pressed = screen
            .controls()
            .into_iter()
            .map(|control| control.action)
            .find(|action| action.name() == "job.retry")
            .expect("a retry button");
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

    #[test]
    fn an_action_round_trips_and_an_unknown_one_is_refused() {
        for action in [
            JobAction::Retry(JobId::new("autumn:job:7f")),
            JobAction::Discard(JobId::new("9")),
            JobAction::Cancel(JobId::new("9")),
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
