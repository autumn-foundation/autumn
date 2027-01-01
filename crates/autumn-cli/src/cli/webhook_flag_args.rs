//! Arguments of `webhook`, `token`, `flags` and `experiments`.

use clap::Subcommand;

use crate::experiments::{self, plan};
use crate::srm;

#[derive(Subcommand)]
pub enum WebhookCommands {
    /// Send a simulated webhook request with a generated HMAC signature.
    Sim {
        /// The provider to simulate (stripe, github, slack, generic).
        provider: String,
        /// The target URL to send the webhook to.
        url: String,
        /// The webhook secret used to sign the request.
        #[arg(long)]
        #[arg(long, env = "AUTUMN_WEBHOOK_SECRET")]
        secret: String,
        /// The payload to send in the request body.
        #[arg(long)]
        payload: String,
        /// Event type to announce, for the providers that carry it in a header
        /// (github: `X-GitHub-Event`, generic: `X-Webhook-Event`).
        ///
        /// Defaults to `sim.event`, which no real handler dispatches on — pass
        /// the event your handler expects (e.g. `--event push`) to exercise it.
        /// Stripe and Slack read their event type from the payload's `type`
        /// field instead, so this is ignored for those two.
        #[arg(long, value_name = "TYPE")]
        event: Option<String>,
    },
}

/// Subcommands for `autumn token`.
#[derive(Subcommand)]
pub enum TokenCommands {
    /// Issue a new API bearer token for a principal and print it to stdout.
    ///
    /// The token is generated with 256 bits of OS-backed randomness and stored
    /// as a SHA-256 hash. It is printed **once** — there is no way to recover
    /// it later. Store it securely (e.g. in a secrets manager).
    ///
    /// # Example
    ///
    ///   TOKEN=$(autumn token issue user:42)
    ///   curl -H "Authorization: Bearer $TOKEN" <http://localhost:3000/api/data>
    #[command(verbatim_doc_comment)]
    Issue {
        /// Principal identifier to associate with the token (e.g. `user:42`).
        principal_id: String,
        /// Human-readable name for the token (e.g. `ci`, `partner-integration`).
        #[arg(long, default_value = "")]
        name: String,
        /// Grant a scope (flat string, e.g. `posts:read`). Repeatable.
        #[arg(long = "scope")]
        scope: Vec<String>,
        /// Optional expiry as an ISO-8601 / SQL timestamp (e.g.
        /// `2026-12-31T23:59:59`). Omit for a non-expiring token.
        #[arg(long)]
        expires_at: Option<String>,
    },
    /// List non-secret metadata for a principal's API tokens.
    ///
    /// Prints name, scopes, expiry, last-used, and revocation status. The raw
    /// token and its hash are never shown.
    ///
    /// # Example
    ///
    ///   autumn token list service:ci
    #[command(verbatim_doc_comment)]
    List {
        /// Principal identifier whose tokens to list (e.g. `service:ci`).
        principal_id: String,
    },
    /// Rotate an API token: revoke it and issue a replacement with the same
    /// name and scopes. Prints the new raw token once.
    ///
    /// # Example
    ///
    ///   autumn token rotate `<RAW_TOKEN>`
    #[command(verbatim_doc_comment)]
    Rotate {
        /// The raw bearer token string to rotate.
        raw_token: String,
    },
    /// Revoke an existing API bearer token.
    ///
    /// Hashes the provided raw token and sets `revoked_at` in the database.
    /// Subsequent requests presenting the token will receive `401 Unauthorized`.
    ///
    /// # Example
    ///
    ///   autumn token revoke `<RAW_TOKEN>`
    #[command(verbatim_doc_comment)]
    Revoke {
        /// The raw bearer token string to revoke.
        raw_token: String,
    },
}

/// Subcommands for `autumn flags`.
#[derive(Subcommand)]
#[allow(clippy::doc_markdown)]
pub enum FlagsCommands {
    /// List all feature flags and their current state.
    List,
    /// Globally enable a flag (all actors will see it as enabled).
    ///
    /// Creates the flag if it does not exist.
    ///
    /// # Example
    ///
    ///   autumn flags enable dark_mode
    ///   autumn flags enable dark_mode --actor ops@example.com
    #[command(verbatim_doc_comment)]
    Enable {
        /// Flag key (must be snake_case).
        key: String,
        /// Actor identifier stored in the change log.
        #[arg(long, value_name = "ACTOR")]
        actor: Option<String>,
    },
    /// Globally disable a flag (all actors will see it as disabled).
    ///
    /// Creates the flag if it does not exist.
    ///
    /// # Example
    ///
    ///   autumn flags disable dark_mode
    #[command(verbatim_doc_comment)]
    Disable {
        /// Flag key.
        key: String,
        /// Actor identifier stored in the change log.
        #[arg(long, value_name = "ACTOR")]
        actor: Option<String>,
    },
    /// Set the percent-rollout gate for a flag (0–100).
    ///
    /// Actors are bucketed deterministically by (flag_name, actor_id) so a
    /// given user never flips between cohorts on repeated requests.
    ///
    /// Use 0 to disable the rollout gate. Use 100 to enable for all actors.
    ///
    /// # Example
    ///
    ///   autumn flags set-rollout new_checkout 10
    ///   autumn flags set-rollout new_checkout 50 --actor ops@example.com
    #[command(name = "set-rollout", verbatim_doc_comment)]
    SetRollout {
        /// Flag key.
        key: String,
        /// Rollout percentage (0–100).
        pct: u8,
        /// Actor identifier stored in the change log.
        #[arg(long, value_name = "ACTOR")]
        actor: Option<String>,
    },
    /// Add an actor to the explicit allowlist for a flag.
    ///
    /// The actor will always see the flag as enabled regardless of the
    /// global gate or rollout percentage.
    ///
    /// # Example
    ///
    ///   autumn flags allow beta_inbox user:42
    #[command(verbatim_doc_comment)]
    Allow {
        /// Flag key.
        key: String,
        /// Actor ID to allowlist (e.g. `user:42`).
        actor_id: String,
        /// Actor identifier stored in the change log.
        #[arg(long, value_name = "ACTOR")]
        actor: Option<String>,
    },
    /// Compare the flags the code reads with the flags in the store.
    ///
    /// Reports three things:
    ///
    ///   - flags the code reads that the store does not hold. Such a flag is
    ///     off for everyone, so a misspelt key hides a feature without an error
    ///   - flags that nobody has changed for a while. A flag that is on for
    ///     everyone, or off for everyone, is a check you can delete
    ///   - flags in the store that nothing in the code reads
    ///
    /// Reads the Rust source and the store. It changes neither.
    ///
    /// Exits 2 when the code reads a flag the store does not hold. With
    /// `--strict`, the other two findings exit 2 as well.
    ///
    /// # Example
    ///
    ///   autumn flags audit
    ///   autumn flags audit --stale-days 90 --ignore checkout_kill_switch
    #[command(verbatim_doc_comment)]
    Audit {
        /// Directory with the application's source. Repeat it for crates
        /// that live elsewhere.
        #[arg(long, value_name = "DIR", default_value = ".")]
        path: Vec<std::path::PathBuf>,
        /// Report a flag that has not changed for this many days.
        #[arg(long, value_name = "DAYS", default_value_t = 30)]
        stale_days: u32,
        /// Leave this flag out of the report, such as a kill switch that is
        /// meant to stay. Repeat it for more flags.
        #[arg(long, value_name = "KEY")]
        ignore: Vec<String>,
        /// Exit 2 on any finding.
        #[arg(long)]
        strict: bool,
    },
}

/// Subcommands for `autumn experiments`.
#[derive(Subcommand)]
#[allow(clippy::doc_markdown)]
pub enum ExperimentsCommands {
    /// List all experiments and their current state.
    List,
    /// Show detailed status for a single experiment.
    ///
    /// # Example
    ///
    ///   autumn experiments status checkout_v2
    #[command(verbatim_doc_comment)]
    Status {
        /// Experiment name.
        name: String,
    },
    /// Update the variant weights for an experiment.
    ///
    /// Existing sticky assignments are NOT re-bucketed. New actors will be
    /// bucketed against the updated weights immediately.
    ///
    /// Weights are specified as comma-separated `variant=weight` pairs. Weights
    /// are relative and do not need to sum to 100.
    ///
    /// # Example
    ///
    ///   autumn experiments set-weights checkout_v2 control=50,treatment=50
    ///   autumn experiments set-weights pricing_v3 control=33,low=33,high=34
    #[command(name = "set-weights", verbatim_doc_comment)]
    SetWeights {
        /// Experiment name.
        name: String,
        /// Variant weights as `"variant=weight,..."` (e.g. `"control=50,treatment=50"`).
        weights: String,
        /// Actor identifier stored in the change log.
        #[arg(long, value_name = "ACTOR")]
        actor: Option<String>,
    },
    /// Conclude an experiment and pin a winning variant.
    ///
    /// After concluding, `assign()` returns the winner for all actors without
    /// emitting new exposure events.
    ///
    /// # Example
    ///
    ///   autumn experiments conclude checkout_v2 treatment
    #[command(verbatim_doc_comment)]
    Conclude {
        /// Experiment name.
        name: String,
        /// Winning variant name.
        winner: String,
        /// Actor identifier stored in the change log.
        #[arg(long, value_name = "ACTOR")]
        actor: Option<String>,
    },
    /// Pin a staff/QA actor to a specific variant, bypassing weight-based bucketing.
    ///
    /// The override is tagged with `is_override = true` in exposure events so
    /// analytics pipelines can exclude overridden assignments from results.
    ///
    /// # Example
    ///
    ///   autumn experiments override checkout_v2 qa@example.com treatment
    #[command(verbatim_doc_comment)]
    Override {
        /// Experiment name.
        name: String,
        /// Actor ID to pin (e.g. `user:42` or `qa@example.com`).
        actor_id: String,
        /// Variant to force for this actor.
        variant: String,
        /// Actor identifier stored in the change log.
        #[arg(long, value_name = "ACTOR")]
        actor: Option<String>,
    },
    /// Check that assignment follows the weights (sample ratio mismatch).
    ///
    /// Counts the actors bucketed into each variant since the weights were
    /// last set (overrides excluded) and runs a chi-square test against the
    /// split the weights predict. A mismatch means something is losing or
    /// duplicating actors on one side, and the experiment's results cannot be
    /// trusted until it is found. Run it before reading any results.
    ///
    /// Assignments in the first --settle seconds after a weight change are
    /// left out: replicas may still bucket with the old weights while they
    /// reload.
    ///
    /// Exits 0 when healthy or inconclusive, 3 on a mismatch.
    ///
    /// # Example
    ///
    ///   autumn experiments srm checkout_v2
    ///   autumn experiments srm checkout_v2 --alpha 0.001 --json
    #[command(verbatim_doc_comment)]
    Srm {
        /// Experiment name.
        name: String,
        /// Significance level: flag a mismatch when p is below this.
        #[arg(long, value_name = "P", default_value_t = srm::DEFAULT_ALPHA, value_parser = srm::parse_alpha)]
        alpha: f64,
        /// Print the report as JSON.
        #[arg(long)]
        json: bool,
        /// Seconds after the last weight change before assignments count.
        #[arg(long, value_name = "SECS", default_value_t = experiments::DEFAULT_SRM_SETTLE_SECS)]
        settle: u32,
    },
    /// Work out how many actors an experiment needs, and how long that takes.
    ///
    /// Give the share of control actors who meet your metric today and the
    /// change you want to be able to detect. The plan prints the actors each
    /// variant needs, how many have enrolled since the weights were last set,
    /// the days left at the pace of the last week, and the smallest change
    /// you could detect now and in the coming weeks.
    ///
    /// Changes are relative: --detect 10% on a baseline of 4% means 4.4%.
    /// The plan is for a two-sided two-proportion z-test of each treatment
    /// against the control, with the significance level split over the
    /// treatments.
    ///
    /// With --weights, plan for a split you have not set. Without a name, no
    /// database is needed.
    ///
    /// # Example
    ///
    ///   autumn experiments plan checkout_v2 --baseline 4% --detect 10%
    ///   autumn experiments plan checkout_v2 --baseline 4% --weights control=90,treatment=10
    ///   autumn experiments plan --weights a=50,b=50 --baseline 4% --detect 10% --per-day 2000
    #[command(verbatim_doc_comment)]
    Plan {
        /// Experiment name.
        #[arg(required_unless_present = "weights")]
        name: Option<String>,
        /// Share of control actors who meet the metric today (e.g. `4%` or `0.04`).
        #[arg(long, value_name = "PCT", value_parser = plan::parse_baseline)]
        baseline: f64,
        /// Relative change to detect (e.g. `10%`). Leave it out to see only what is detectable.
        #[arg(long, value_name = "PCT", value_parser = plan::parse_lift)]
        detect: Option<f64>,
        /// Plan for these weights (`"variant=weight,..."`) instead of the experiment's own.
        #[arg(long, value_name = "WEIGHTS")]
        weights: Option<String>,
        /// Variant to compare the others with [default: `control`, else the first].
        #[arg(long, value_name = "VARIANT")]
        control: Option<String>,
        /// New actors a day over all variants, instead of the measured pace.
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..))]
        per_day: Option<u32>,
        /// Significance level: the chance of reporting a change when there is none.
        #[arg(long, value_name = "P", default_value_t = plan::DEFAULT_ALPHA, value_parser = srm::parse_alpha)]
        alpha: f64,
        /// Chance of showing a change that is really there.
        #[arg(long, value_name = "P", default_value_t = plan::DEFAULT_POWER, value_parser = plan::parse_power)]
        power: f64,
        /// Print the plan as JSON.
        #[arg(long)]
        json: bool,
    },
}
