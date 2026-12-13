//! Arguments of `release` and `deploy`.

use clap::Subcommand;

/// Subcommands for `autumn release`.
#[derive(Subcommand)]
pub enum ReleaseCommands {
    /// Emit production-ready deployment files at the project root.
    ///
    /// Default (no --target): Dockerfile + .dockerignore + autumn.production.toml.example.
    /// --target fly                    : also emits fly.toml.
    /// --target docker-compose         : also emits docker-compose.yml with app + Postgres.
    /// --target azure-container-apps   : also emits main.tf, variables.tf, outputs.tf,
    ///                                   terraform.tfvars.example,
    ///                                   .github/workflows/azure-deploy.yml, and
    ///                                   azure-cutover.sh.
    /// --target aws-app-runner         : also emits main.tf, variables.tf, outputs.tf, and
    ///                                   terraform.tfvars.example (ECR + App Runner + RDS,
    ///                                   no CI workflow — fast/minimal path).
    /// --target aws-ecs                : also emits main.tf, variables.tf, outputs.tf,
    ///                                   terraform.tfvars.example, and
    ///                                   .github/workflows/aws-deploy.yml (VPC/ALB/ECS
    ///                                   Fargate/RDS — production path).
    /// --target gcp-cloud-run          : also emits main.tf, variables.tf, outputs.tf,
    ///                                   terraform.tfvars.example, and
    ///                                   .github/workflows/gcp-deploy.yml (Artifact
    ///                                   Registry + Cloud Run + Cloud SQL behind a VPC
    ///                                   connector, opt-in Memorystore Redis).
    /// --target kubernetes             : also emits a Helm chart (deploy/helm/) and a
    ///                                   Kustomize base (deploy/kustomize/base/). Each
    ///                                   role gets its own workload (see --roles). Both
    ///                                   have /startup, /live and /ready probes, a `preStop`
    ///                                   hook, a grace period longer than the drain
    ///                                   window, a `PodDisruptionBudget`, and opt-in
    ///                                   Argo Rollouts or Flagger canaries.
    Init {
        /// Overwrite existing files instead of erroring on collision.
        #[arg(long)]
        force: bool,
        /// Deployment target: fly | docker-compose | azure-container-apps | aws-app-runner |
        /// aws-ecs | gcp-cloud-run | kubernetes (omit for bare Dockerfile).
        #[arg(long, value_name = "TARGET")]
        target: Option<String>,
        /// Scaffold a split topology. For `--target docker-compose`: the `app`
        /// service runs the web role and a new `worker` service runs jobs and
        /// the scheduler, both on the shared `postgres` jobs backend. For
        /// `--target kubernetes` and `--target fly`: a `web` and a `worker`
        /// workload. The default output is one combined service.
        #[arg(long)]
        split_workers: bool,
        /// The roles that get a workload. Only for `--target kubernetes` and
        /// `--target fly`. Each is a built-in role or a `[roles.<name>]`
        /// preset in autumn.toml. Default: `combined`. With presets or
        /// `--split-workers`: `web`, `worker`, then each preset.
        #[arg(long, value_name = "ROLE", value_delimiter = ',')]
        roles: Vec<String>,
    },
}

/// Subcommands for `autumn deploy`.
#[derive(Subcommand)]
pub enum DeployCommands {
    /// Run the deploy preflight and report pass/fail.
    ///
    /// Checks SSH reachability, signing-secret presence, database URL, and that
    /// `migrate check` is clean. Exits non-zero if any check fails. Also runs
    /// (config-gated) as a section of `autumn doctor`.
    Check,

    /// Print the systemd unit and the ordered zero-downtime deploy plan.
    ///
    /// Pure dry-run — renders the plan without touching anything remote.
    Plan,

    /// Run the preflight, then perform a REAL on-demand rollback over SSH.
    ///
    /// Resolves the previous release on the target, brings its slot back up,
    /// flips the proxy back to it, repoints `current`, and re-probes `/ready`.
    /// Fails loudly (non-zero) when there is no previous release to roll back to.
    ///
    /// With `[deploy] hosts` this rolls back EVERY host, newest first, continuing
    /// past a host that fails (each is reported) and exiting non-zero if any host
    /// did not come back.
    Rollback {
        /// Roll back only this host; repeat the flag for several (issue #1621).
        ///
        /// Each value must appear in `[deploy] hosts`. The hosts left out keep
        /// running whatever they are running now, so the fleet may end up mixed.
        #[arg(long, value_name = "HOST")]
        only: Vec<String>,
    },

    /// Run the preflight, then perform a REAL deploy over SSH.
    ///
    /// Aborts before touching the server if preflight fails, then uploads the
    /// `autumn build --embed` release binary, writes the (0600) env file and the
    /// systemd unit, enables the service, and gates on `/ready` — a first deploy
    /// installs the proxy and stands the release up behind it; a redeploy runs a
    /// zero-downtime cutover and auto-rolls-back the candidate on a pre-cutover
    /// failure.
    ///
    /// With `[deploy] hosts` the hosts are replaced ONE AT A TIME in declaration
    /// order, migrations run exactly once, and a mid-rollout failure halts the
    /// rollout and rolls the hosts that already cut over back.
    Up {
        /// Deploy only this host; repeat the flag for several (issue #1621).
        ///
        /// Each value must appear in `[deploy] hosts`. A REPAIR LEVER, not a faster
        /// deploy: the skipped hosts keep their current release, so finish with a
        /// full `autumn deploy up` to converge the fleet.
        #[arg(long, value_name = "HOST")]
        only: Vec<String>,

        /// Halt and FREEZE a failed rollout instead of rolling the cut-over hosts
        /// back (issue #1621).
        ///
        /// Every host is left exactly as it is — including the ones already on the
        /// new release — and named in the final state table, so the failure can be
        /// inspected before anything else moves.
        #[arg(long)]
        no_rollback: bool,

        /// Bake each host for this many seconds after its cutover, and roll it
        /// back when the error rate or latency is too high (issue #3069).
        ///
        /// Overrides `[deploy.bake] duration_secs`. `0` turns the bake off.
        #[arg(long, value_name = "SECS")]
        bake_secs: Option<u64>,
    },

    /// Report every configured host's deploy state, read-only (issue #1621).
    ///
    /// One row per `[deploy] hosts` entry: mode, deployed release (from the
    /// `current` symlink), live slot, /ready status, maintenance flag, and proxy
    /// port — plus version drift (hosts on different releases) and state drift
    /// (per-host marker damage that will fail the NEXT deploy closed). Touches
    /// nothing; safe mid-incident.
    Status {
        /// Emit the stable JSON report on stdout instead of the table.
        #[arg(long)]
        json: bool,
        /// Exit non-zero when ANY drift is detected, so drift is alertable from
        /// cron. The default exits 0 — status is a report, not a judgement.
        #[arg(long)]
        strict: bool,
    },

    /// Fleet-wide maintenance mode over SSH (issue #1621).
    ///
    /// Applies to the DEPLOY-CONFIGURED host(s) — `[deploy] host` or `[deploy]
    /// hosts` — unlike the top-level `autumn maintenance`, which only writes this
    /// machine's own working directory. Best-effort: every host is attempted, the
    /// per-host table names what changed, and the command exits non-zero if any
    /// host failed (the changed hosts are NOT reversed).
    ///
    /// Maintenance mode does NOT drain a host from your load balancer: /ready
    /// stays 200 by design, so a maintained host keeps taking traffic and answers
    /// it with 503. Drain at the load balancer if you need a host out of rotation.
    #[command(subcommand)]
    Maintenance(DeployMaintenanceCommands),
}

/// Subcommands for `autumn deploy maintenance` (issue #1621).
#[derive(Subcommand)]
pub enum DeployMaintenanceCommands {
    /// Enable maintenance mode on every configured deploy host.
    ///
    /// Writes the same flag file the local `autumn maintenance on` writes, to the
    /// per-app shared dir on each host (and, for hosts still running pre-#1621
    /// units, to the current release's tmp/ dir), so running apps react within
    /// 500 ms without a restart.
    ///
    /// # Examples
    ///
    ///   autumn deploy maintenance on
    ///   autumn deploy maintenance on --message "Upgrading database schema"
    ///   autumn deploy maintenance on --readonly
    ///   autumn deploy maintenance on --allow-ips 10.0.0.0/8 --bypass-header X-Dev-Bypass:mytoken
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
    /// Disable maintenance mode on every configured deploy host.
    ///
    /// Removes the flag file(s); a host where maintenance was already off is a
    /// success, not an error.
    Off,
}
