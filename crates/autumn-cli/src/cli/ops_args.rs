//! Arguments of `maintenance`, `canary`, `load-shed`, `logs`, `alert` and `slo`.

use std::num::{NonZeroU64, NonZeroUsize};
use std::path::PathBuf;

use clap::Subcommand;

use crate::{logs_triage, maintenance, slo};

/// Subcommands for `autumn maintenance`.
#[derive(Subcommand)]
pub enum MaintenanceCommands {
    /// Enable maintenance mode: write the flag file so running replicas return 503.
    ///
    /// Exits 0 on success. The running app detects the flag within 500 ms.
    ///
    /// # Examples
    ///
    ///   autumn maintenance on
    ///   autumn maintenance on --message "Upgrading database schema"
    ///   autumn maintenance on --readonly
    ///   autumn maintenance on --allow-ips 10.0.0.0/8 --bypass-header X-Dev-Bypass:mytoken
    #[command(verbatim_doc_comment)]
    On {
        /// Human-readable message shown to users in the 503 response body.
        #[arg(long, value_name = "MSG")]
        message: Option<String>,
        /// CIDR block or IP address whose requests bypass maintenance.
        /// Repeatable: `--allow-ips 10.0.0.0/8 --allow-ips 172.16.0.1`
        #[arg(long, value_name = "CIDR")]
        allow_ips: Vec<String>,
        /// Allow GET, HEAD, OPTIONS through while blocking writes.
        #[arg(long)]
        readonly: bool,
        /// Bypass header in NAME:VALUE format.
        /// Requests carrying this header+value bypass the 503.
        /// Example: `--bypass-header X-Autumn-Maintenance-Bypass:mytoken`
        #[arg(long, value_name = "NAME:VALUE")]
        bypass_header: Option<String>,
    },
    /// Disable maintenance mode: remove the flag file so replicas resume normal traffic.
    ///
    /// Exits 0 on success (or when maintenance was already off).
    Off,
    /// Find the quietest time for a maintenance window in the access log.
    ///
    /// Counts, per minute, the requests maintenance mode would have refused,
    /// and prints the start times (UTC) whose busiest window refused the
    /// fewest. A log of 14 days or more tells the days of the week apart. For
    /// each availability SLO in autumn.toml, prints how much of its 30-day
    /// error budget the window would spend. Changes nothing. Exit 1 when the
    /// config or the log cannot be read.
    ///
    /// # Examples
    ///
    ///   autumn maintenance plan --log access.log --for 20m
    ///   autumn maintenance plan --log access.log --for 1h30m --readonly
    #[command(verbatim_doc_comment)]
    Plan {
        /// The access log of every replica. `-` reads standard input.
        #[arg(long, value_name = "FILE")]
        log: PathBuf,
        /// How long the window lasts, from 1m to 12h.
        #[arg(long = "for", value_name = "DURATION", value_parser = maintenance::plan::parse_window)]
        window: i64,
        /// Plan for `maintenance on --readonly`, which refuses only writes.
        #[arg(long)]
        readonly: bool,
        /// How many windows to show.
        #[arg(long, value_name = "N", default_value_t = maintenance::plan::DEFAULT_TOP)]
        top: usize,
    },
}

/// Subcommands for `autumn canary`.
#[derive(Subcommand)]
pub enum CanaryCommands {
    /// Signal a canary rollback: write the flag file so the canary replica
    /// drains (/ready → 503) and exits cleanly without a manual SIGTERM.
    ///
    /// The running replica detects the flag within ~500 ms.
    ///
    /// # Examples
    ///
    ///   autumn canary rollback
    ///   autumn canary rollback --reason "error rate spiked" --by ci-controller
    #[command(verbatim_doc_comment)]
    Rollback {
        /// Human-readable reason recorded in the rollback flag.
        #[arg(long, value_name = "REASON")]
        reason: Option<String>,
        /// Identifier of the actor or controller requesting the rollback.
        #[arg(long, value_name = "WHO")]
        by: Option<String>,
    },
    /// Promote the canary: clear any pending rollback flag.
    ///
    /// Shifting platform traffic to 100% remains a platform action.
    Promote,
    /// Report whether a canary rollback is currently pending.
    Status,
    /// Decide whether the canary is slower than stable, by its whole latency
    /// distribution rather than one percentile.
    ///
    /// Reads two request logs (one latency per line: a number of
    /// milliseconds, a JSON access-log line with `duration_ms`, or a text
    /// access-log line with `duration_ms: ` or `=`), sketches each one in fixed
    /// memory and runs a one-sided Kolmogorov-Smirnov test. A canary whose
    /// median doubled under an unchanged p99 fails; a faster canary never
    /// does. Exits 0 when the canary is not slower, 2 when it is, 1 when a
    /// log cannot be read.
    ///
    /// # Examples
    ///
    ///   autumn canary verdict --baseline stable.log --candidate canary.log
    ///   autumn canary verdict --baseline stable.log --candidate canary.log \
    ///       --significance 0.001 --rollback
    ///   autumn canary verdict --baseline stable.log --candidate canary.log \
    ///       --by-route
    ///   autumn canary verdict --baseline stable.log --candidate canary.log \
    ///       --errors
    ///   autumn canary verdict --baseline stable.log --candidate canary.log \
    ///       --by-route --errors
    ///   autumn canary verdict --baseline stable.log --candidate canary.log \
    ///       --errors --log-families
    #[command(verbatim_doc_comment)]
    Verdict {
        /// Request log of the stable version.
        #[arg(long, value_name = "FILE")]
        baseline: PathBuf,
        /// Request log of the canary.
        #[arg(long, value_name = "FILE")]
        candidate: PathBuf,
        /// False-alarm rate of the test: the chance that a canary drawn from
        /// stable's distribution is called slower.
        #[arg(long, value_name = "ALPHA", default_value_t = 0.01)]
        significance: f64,
        /// Relative accuracy of the latency sketches.
        #[arg(long, value_name = "FRACTION", default_value_t = 0.01)]
        accuracy: f64,
        /// When the canary is slower, also write the rollback flag (as
        /// `autumn canary rollback` does) so the canary replica drains.
        #[arg(long)]
        rollback: bool,
        /// Judge each `METHOD route` of the access log on its own, so a slow
        /// route that carries little traffic is not hidden by the rest. The
        /// significance is split over the routes tested (Bonferroni).
        #[arg(long)]
        by_route: bool,
        /// With --by-route, the fewest requests a route needs in each log to
        /// be tested.
        #[arg(long, value_name = "N", default_value_t = 30, requires = "by_route")]
        min_requests: u64,
        /// With --by-route, the most routes kept apart; the rest share one
        /// `(other routes)` sketch.
        #[arg(long, value_name = "N", default_value_t = 256, requires = "by_route")]
        max_routes: usize,
        /// Also fail when the canary answers 5xx more often than stable (a
        /// one-sided Fisher exact test on the `status` fields). A canary that
        /// fails fast looks faster, so latency alone passes it. The
        /// significance is split over the two tests. With --by-route, each
        /// route gets its own error test too, so a burst of 5xx on one quiet
        /// route is not diluted by the rest.
        #[arg(long)]
        errors: bool,
        /// Also fail when the canary logs a WARN or ERROR family (grouped as
        /// `autumn logs triage` groups them) more often per request than
        /// stable: an error stable never had, or a known warning at a higher
        /// rate. Point both logs at the full application log. The
        /// significance is split over the latency, error and family tests.
        #[arg(long, conflicts_with = "by_route")]
        log_families: bool,
    },
    /// Watch the canary's log as it is written and stop it as soon as it is
    /// shown slower or failing more than stable, with anytime-valid tests.
    ///
    /// Re-running `verdict` on a growing log every minute raises the chance
    /// of a false alarm with every look. `watch` reads the canary's log as a
    /// stream (`-` reads standard input) and counts each request as slow
    /// (longer than stable's --slow-quantile latency) and as failed (`5xx`,
    /// when stable's log has `status`). Each count is tested against an
    /// upper confidence bound on stable's rate with a mixture likelihood
    /// ratio, so the chance that a canary drawn from stable's distribution
    /// ever raises the alarm, however long the stream, stays under
    /// --significance. Exits 2 on the alarm (at the line that raised it), 0
    /// when the stream ends or --max-requests is reached without one, 1
    /// when a log cannot be read.
    ///
    /// # Examples
    ///
    ///   kubectl logs -f -l app=shop,track=canary --tail=-1 \
    ///       --max-log-requests=20 | \
    ///       autumn canary watch --baseline stable.log --candidate -
    ///   autumn canary watch --baseline stable.log --candidate canary.log \
    ///       --max-requests 5000 --warmup 50 --slow-quantile 0.99
    #[command(verbatim_doc_comment)]
    Watch {
        /// Request log of the stable version. Read once, so a pipe works:
        /// `<(kubectl logs …)`, or `-` for standard input when the canary
        /// is a file.
        #[arg(long, value_name = "FILE")]
        baseline: PathBuf,
        /// Request log of the canary. `-` reads standard input.
        #[arg(long, value_name = "FILE")]
        candidate: PathBuf,
        /// The chance that a canary drawn from stable's distribution ever
        /// raises the alarm over the whole stream.
        #[arg(long, value_name = "ALPHA", default_value_t = 0.01)]
        significance: f64,
        /// Stable's latency quantile above which a canary request counts as
        /// slow.
        #[arg(long, value_name = "Q", default_value_t = 0.95)]
        slow_quantile: f64,
        /// Relative accuracy of the sketch that finds stable's quantile.
        #[arg(long, value_name = "FRACTION", default_value_t = 0.01)]
        accuracy: f64,
        /// Stop without an alarm after this many canary requests.
        #[arg(long, value_name = "N")]
        max_requests: Option<u64>,
        /// Read the first N canary requests without testing them, so a cold
        /// start (empty caches, a pool still filling) is not judged.
        #[arg(long, value_name = "N", default_value_t = 0)]
        warmup: u64,
        /// On the alarm, also write the rollback flag (as `autumn canary
        /// rollback` does). The flag is written in the current directory, so
        /// it drains the canary only when the watch runs in the canary's
        /// working directory; from a controller, run `autumn canary rollback`
        /// in the canary on exit 2 instead.
        #[arg(long)]
        rollback: bool,
    },
}

/// Subcommands for `autumn load-shed`.
#[derive(Subcommand)]
pub enum LoadShedCommands {
    /// Count the requests of an access log the ceiling would have refused.
    ///
    /// Each line of the access log says when a request ended and how long it
    /// took, so the log holds how many ran at the same time. The command
    /// replays them against the ceiling the app would use
    /// (`server.max_concurrent_requests`, the capacity contract or the default
    /// of the profile). It prints what the ceiling refuses, by route, and the
    /// lowest ceiling that refuses nothing. Set `AUTUMN_ENV=prod` to check the
    /// ceiling of the prod profile. Changes nothing. Exits 0 when nothing is
    /// refused, 2 when something is, 1 when the config or a log cannot be
    /// read.
    ///
    /// # Examples
    ///
    ///   autumn load-shed replay --log shop-1.log
    ///   autumn load-shed replay --log shop-1.log --log shop-2.log --limit 64
    #[command(verbatim_doc_comment)]
    Replay {
        /// The access log of one replica; repeat it for more replicas. The
        /// ceiling is per replica, so each log is judged alone. `-` reads
        /// standard input.
        #[arg(long, value_name = "FILE", required = true)]
        log: Vec<PathBuf>,
        /// Try this ceiling, and not the one of the app.
        #[arg(long, value_name = "N")]
        limit: Option<NonZeroUsize>,
    },
}

/// Subcommands for `autumn drain`.
#[derive(Subcommand)]
pub enum DrainCommands {
    /// Find the requests of an access log a restart would have cut off.
    ///
    /// On the stop signal the app waits `server.prestop_grace_secs`, then
    /// gives running requests `server.shutdown_timeout_secs` to finish. The
    /// platform can kill the process before that. The access log says how
    /// long each request ran, so the command can tell which ones do not fit.
    /// It prints how often a restart would cut one, the routes, the worst
    /// moment, and the limits that cut none. Set `AUTUMN_ENV=prod` to use the
    /// limits of the prod profile. Changes nothing. Exits 0 when nothing is
    /// cut, 2 when something is, 1 when the config or a log cannot be read.
    ///
    /// # Examples
    ///
    ///   autumn drain replay --log shop-1.log --kill-after 30
    ///   autumn drain replay --log shop-1.log --log shop-2.log --timeout 60
    #[command(verbatim_doc_comment)]
    Replay {
        /// The access log of one replica; repeat it for more replicas. Each
        /// log is judged alone. `-` reads standard input.
        #[arg(long, value_name = "FILE", required = true)]
        log: Vec<PathBuf>,
        /// Seconds from the stop signal until the platform kills the process:
        /// `terminationGracePeriodSeconds` on Kubernetes (30 when not set,
        /// less the time of a `preStop` hook), `docker stop --timeout` (10
        /// when not set), `TimeoutStopSec` of systemd.
        #[arg(long, value_name = "SECS")]
        kill_after: Option<NonZeroU64>,
        /// Try this `server.shutdown_timeout_secs`, and not the one of the
        /// app.
        #[arg(long, value_name = "SECS")]
        timeout: Option<u64>,
    },
}

/// Subcommands for `autumn schedule`.
#[derive(Subcommand)]
pub enum ScheduleCommands {
    /// Print when each scheduled task runs next, and name the ones that never
    /// will.
    ///
    /// The scheduler reads a cron expression and its time zone when the app
    /// starts. A bad expression is one line in the log, and the task never
    /// runs. A bad time zone name is one line, and the task runs in UTC. This
    /// command finds both before you deploy. It also prints the runs that a
    /// clock change in the next year skips, moves or repeats, and the tasks
    /// that start in the same second.
    ///
    /// It reads the `#[scheduled]` tasks the app declares, also one that the
    /// app does not pass to `.tasks(...)`. Runs no task. Exits 0 when each
    /// task runs, 2 when one never runs or its time zone is unknown, 1 when
    /// the app cannot be built or read.
    ///
    /// # Examples
    ///
    ///   autumn schedule forecast
    ///   autumn schedule forecast --days 31 --from 2027-03-01T00:00:00Z
    #[command(verbatim_doc_comment)]
    Forecast(ScheduleForecastArgs),
}

/// Arguments for `autumn schedule forecast`.
#[derive(clap::Args, Clone, Debug)]
pub struct ScheduleForecastArgs {
    /// Days to count runs for.
    #[arg(long, value_name = "N", default_value_t = 7,
          value_parser = clap::value_parser!(u16).range(1..=i64::from(crate::schedule::MAX_DAYS)))]
    pub days: u16,
    /// Start at this time (RFC 3339), and not now.
    #[arg(long, value_name = "TIME")]
    pub from: Option<autumn_web::time::Timestamp>,
    /// Read the graph that `autumn graph show --manifest` wrote, and do not
    /// build the app.
    #[arg(long, value_name = "PATH", conflicts_with_all = ["package", "bin", "features", "all_features", "no_default_features", "release"])]
    pub graph: Option<String>,
    /// Package to inspect (for workspaces).
    #[arg(short, long)]
    pub package: Option<String>,
    /// Binary target to inspect (for packages with multiple bin targets).
    #[arg(long, value_name = "BIN")]
    pub bin: Option<String>,
    /// Cargo features to build the inspected binary with (repeatable).
    #[arg(long, value_name = "FEATURES")]
    pub features: Vec<String>,
    /// Build the inspected binary with all Cargo features enabled.
    #[arg(long)]
    pub all_features: bool,
    /// Build the inspected binary without default Cargo features.
    #[arg(long)]
    pub no_default_features: bool,
    /// Inspect the release binary rather than the debug one.
    #[arg(long)]
    pub release: bool,
}

/// Subcommands for `autumn logs`.
#[derive(Subcommand)]
pub enum LogsCommands {
    /// Group the warnings and errors of a log into families, and name the
    /// ones a baseline log does not have.
    ///
    /// Reads Autumn's log (JSON or text, with or without colours), keeps the
    /// WARN and ERROR events, masks every word that holds a digit (ids,
    /// UUIDs, durations, addresses) and merges templates of one level and
    /// target whose words overlap by --similarity. Prints the families by
    /// count with their share, first and last time seen and an example.
    /// With --baseline, each family is matched against the baseline's and
    /// the ones it lacks are marked NEW. Exits 0, or 2 when a baseline is
    /// given and the log has a new family, or 1 when a log cannot be read.
    ///
    /// # Examples
    ///
    ///   autumn logs triage --log app.log
    ///   kubectl logs -l app=shop --tail=-1 | autumn logs triage --log -
    ///   autumn logs triage --log canary.log --baseline stable.log
    #[command(verbatim_doc_comment)]
    Triage {
        /// The log to triage. `-` reads standard input.
        #[arg(long, value_name = "FILE")]
        log: PathBuf,
        /// A log to compare against (the stable replica's, or an earlier
        /// day's). Families it lacks are NEW, and the command exits 2.
        #[arg(long, value_name = "FILE")]
        baseline: Option<PathBuf>,
        /// The lowest level kept.
        #[arg(long, value_enum, default_value = "warn")]
        level: logs_triage::Level,
        /// How much two templates' word sets must overlap (Jaccard, 0 to 1)
        /// to be one family.
        #[arg(long, value_name = "FRACTION", default_value_t = logs_triage::DEFAULT_SIMILARITY)]
        similarity: f64,
        /// The most families printed.
        #[arg(long, value_name = "N", default_value_t = 20)]
        top: usize,
        /// The most distinct templates kept per log. Events past it are
        /// counted, not grouped, and a baseline comparison is reported as
        /// incomplete (exit 1).
        #[arg(long, value_name = "N", default_value_t = logs_triage::DEFAULT_MAX_TEMPLATES)]
        max_templates: usize,
    },
}

/// Subcommands for `autumn alert`.
#[derive(Subcommand)]
pub enum AlertCommands {
    /// Send a synthetic test alert through each configured delivery channel and
    /// report per-channel success or an actionable error (issue #1630).
    ///
    /// Exercises the outbound-HTTP transports the runtime installs —
    /// `PagerDuty`, Slack, Discord, and the generic signed webhook — using the
    /// exact same channel implementations, so a green run proves real wiring
    /// before an incident. Reads the effective `[alerts]` config (env vars and
    /// profiles honoured, just like the server).
    Test {
        /// Only fire through the named channel (pagerduty, slack, discord,
        /// webhook). Omit to fire through every configured channel.
        #[arg(long)]
        channel: Option<String>,
    },
}

#[derive(Subcommand)]
pub enum SloCommands {
    /// Generate Prometheus rules, a Grafana dashboard and analysis templates.
    ///
    /// Reads the `[[slo]]` tables in autumn.toml (issue #3069). The output is
    /// deterministic, so you can commit it and check it in CI with `--check`.
    Generate(SloGenerateArgs),
    /// Grade every SLO against a request log, with no Prometheus.
    ///
    /// Reads Autumn's access log (JSON or text, one `request served` event
    /// per line) and counts the events the generated rules would count. For
    /// each SLO it prints the good ratio, the share of the error budget the
    /// log spent, and a verdict; for a latency SLO, also the tightest
    /// `threshold_ms` the traffic meets. Exit 0 when every SLO is met, 2 when
    /// one is missed, 1 when the config or the log cannot be read.
    ///
    /// # Examples
    ///
    ///   autumn slo check --log access.log
    ///   kubectl logs -l app=shop --tail=-1 | autumn slo check --log -
    #[command(verbatim_doc_comment)]
    Check {
        /// The request log. `-` reads standard input.
        #[arg(long, value_name = "FILE")]
        log: PathBuf,
    },
    /// Replay the burn-rate alerts over a request log: when would they fire?
    ///
    /// Runs the three alerts `autumn slo generate` writes for each SLO
    /// (14.4x over 1h/5m, 6x over 6h/30m, 1x over 3d/6h) once a minute over
    /// the log's timestamps, with exact counts and no Prometheus. Prints when
    /// each alert would have fired and resolved, and its peak burn rate.
    /// Exit 0 when no page alert fires, 2 when one does, 1 when the config or
    /// the log cannot be read.
    ///
    /// # Examples
    ///
    ///   autumn slo replay --log incident.log
    ///   kubectl logs -l app=shop --tail=-1 --since=24h | \
    ///       autumn slo replay --log -
    #[command(verbatim_doc_comment)]
    Replay {
        /// The request log. `-` reads standard input.
        #[arg(long, value_name = "FILE")]
        log: PathBuf,
    },
    /// Suggest a first set of `[[slo]]` tables from a request log.
    ///
    /// Reads the log `autumn slo check` reads and prints, as TOML, an
    /// availability and a latency SLO over all routes and a latency SLO for
    /// each of the busiest routes. Each is the tightest objective that leaves
    /// half of its error budget unspent on this log, and that the log is long
    /// enough to show. An SLI and route that autumn.toml already covers is
    /// left out. Exit 1 when the config or the log cannot be read.
    ///
    /// # Examples
    ///
    ///   autumn slo suggest --log access.log
    ///   kubectl logs -l app=shop --tail=-1 | \
    ///       autumn slo suggest --log - >> autumn.toml
    #[command(verbatim_doc_comment)]
    Suggest {
        /// The request log. `-` reads standard input.
        #[arg(long, value_name = "FILE")]
        log: PathBuf,
        /// How many of the busiest routes get their own latency SLO.
        #[arg(long, value_name = "N", default_value_t = slo::suggest::DEFAULT_ROUTES)]
        routes: usize,
    },
}

#[derive(clap::Args)]
pub struct SloGenerateArgs {
    /// Directory for the generated files.
    #[arg(long, value_name = "DIR", default_value = slo::DEFAULT_OUT_DIR)]
    pub out_dir: PathBuf,
    /// Application name for labels and object names. Default: `[deploy]
    /// app_name`, then the package name.
    #[arg(long, value_name = "NAME")]
    pub app: Option<String>,
    /// Extra label matchers for every query, for example 'job="shop"'.
    #[arg(long, value_name = "MATCHERS")]
    pub selector: Option<String>,
    /// Prometheus address in the analysis templates.
    #[arg(long, value_name = "URL", default_value = slo::DEFAULT_PROMETHEUS_URL)]
    pub prometheus_url: String,
    /// A label on the `PrometheusRule` object, for a Prometheus
    /// `ruleSelector`, for example 'release=kube-prometheus-stack'. Repeat it
    /// for more labels.
    #[arg(long, value_name = "NAME=VALUE")]
    pub rule_label: Vec<String>,
    /// Compare with the files in --out-dir; write nothing. Exit 1 on drift.
    #[arg(long)]
    pub check: bool,
}
