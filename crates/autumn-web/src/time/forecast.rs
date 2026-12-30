//! When a `#[scheduled(cron = "...")]` task runs, without running it.
//!
//! [`CronForecast`] uses the scheduler's own expression parser, time zone
//! lookup and occurrence search, so its answer is the time the scheduler
//! starts the task. `autumn schedule forecast` is built on it.
//!
//! Needs the `cron-forecast` feature.

use jiff::Timestamp;
use jiff::tz::TimeZone;

use super::cron::CronZoned;
use crate::app::scheduler::{cron_time_zone, parse_cron_expression};

/// Why a schedule has no forecast.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum CronForecastError {
    /// The cron expression does not parse. The scheduler logs one error at
    /// start and never runs the task.
    #[error("{0}")]
    Expression(String),
    /// The time zone name is unknown. The scheduler logs one warning at start
    /// and runs the task in UTC.
    #[error("unknown time zone `{0}`")]
    TimeZone(String),
}

/// The run times of one cron schedule.
///
/// ```
/// use autumn_web::time::Timestamp;
/// use autumn_web::time::forecast::CronForecast;
///
/// let nightly = CronForecast::new("0 0 3 * * *", Some("America/New_York"))?;
/// let noon: Timestamp = "2026-12-30T12:00:00Z".parse().unwrap();
/// let next = nightly.next_after(noon).unwrap();
/// assert_eq!(next.to_string(), "2026-12-31T08:00:00Z");
/// # Ok::<(), autumn_web::time::forecast::CronForecastError>(())
/// ```
#[derive(Debug, Clone)]
pub struct CronForecast {
    cron: croner::Cron,
    zone: TimeZone,
}

impl CronForecast {
    /// Read a cron expression and an IANA time zone name, UTC if `None`.
    ///
    /// # Errors
    ///
    /// [`CronForecastError`] when the scheduler would not accept one of them.
    pub fn new(expression: &str, timezone: Option<&str>) -> Result<Self, CronForecastError> {
        let cron = parse_cron_expression(expression)
            .map_err(|error| CronForecastError::Expression(error.to_string()))?;
        let zone = match timezone {
            None => TimeZone::UTC,
            Some(name) => {
                cron_time_zone(name).ok_or_else(|| CronForecastError::TimeZone(name.to_owned()))?
            }
        };
        Ok(Self { cron, zone })
    }

    /// The time zone the expression is read in.
    #[must_use]
    pub const fn zone(&self) -> &TimeZone {
        &self.zone
    }

    /// The first run later than `after`. `None` when no run is left, for
    /// example for February 30.
    #[must_use]
    pub fn next_after(&self, after: Timestamp) -> Option<Timestamp> {
        self.cron
            .find_next_occurrence(&CronZoned::new(after, self.zone.clone()), false)
            .ok()
            .map(|next| next.timestamp())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ts(text: &str) -> Timestamp {
        text.parse().expect("timestamp")
    }

    fn runs(expression: &str, zone: &str, after: &str, count: usize) -> Vec<String> {
        let forecast = CronForecast::new(expression, Some(zone)).expect("schedule");
        std::iter::successors(forecast.next_after(ts(after)), |last| {
            forecast.next_after(*last)
        })
        .take(count)
        .map(|run| run.to_string())
        .collect()
    }

    #[test]
    fn a_list_of_times_is_skipped_by_the_clock_change_and_a_single_time_is_not() {
        // 02:00 to 03:00 does not happen in New York on 2027-03-14.
        assert_eq!(
            runs(
                "0 30 2 * * *",
                "America/New_York",
                "2027-03-14T00:00:00Z",
                1
            ),
            ["2027-03-14T07:00:00Z"]
        );
        assert_eq!(
            runs(
                "0 0,30 2 * * *",
                "America/New_York",
                "2027-03-14T00:00:00Z",
                1
            ),
            ["2027-03-15T06:00:00Z"]
        );
    }

    #[test]
    fn what_the_scheduler_refuses_is_an_error() {
        assert!(matches!(
            CronForecast::new("every day", None),
            Err(CronForecastError::Expression(_))
        ));
        assert_eq!(
            CronForecast::new("0 0 3 * * *", Some("US/Easten")).err(),
            Some(CronForecastError::TimeZone("US/Easten".to_owned()))
        );
    }

    #[test]
    fn a_date_that_never_comes_has_no_next_run() {
        let forecast = CronForecast::new("0 0 0 30 2 *", None).expect("parses");
        assert_eq!(forecast.next_after(ts("2026-12-30T00:00:00Z")), None);
        assert_eq!(forecast.zone(), &TimeZone::UTC);
    }
}
