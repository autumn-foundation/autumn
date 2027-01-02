//! Arguments of `jobs`, `capsule` and `edge`.

use std::time::Duration;

use clap::Subcommand;

use crate::jobs::forecast;
use crate::{edge, edge_bundle};

/// Subcommands for `autumn jobs`.
#[derive(Subcommand, Clone, Debug, PartialEq, Eq)]
pub enum JobsSubcommands {
    /// Emit the effective drained-queue manifest the running app declares.
    ///
    /// Compiles the application (debug profile) and runs it under
    /// `AUTUMN_DUMP_JOBS=1` to capture the ground-truth drained-queue set — the
    /// configured `[jobs.queues]` unioned with every `#[job(queue = "…")]`-declared
    /// queue — without starting the HTTP server or connecting to a database.
    /// Writes a TOML `queues = [...]` document to `<path>`, which `autumn doctor`
    /// consumes via `[jobs.fleet] manifest = "<path>"`.
    Manifest {
        /// Path to write the manifest to (e.g. `target/jobs-manifest.toml`).
        #[arg(value_name = "PATH")]
        path: String,
        /// Package to inspect (for workspaces).
        #[arg(short, long)]
        package: Option<String>,
        /// Binary target to inspect (for packages with multiple bin targets).
        #[arg(long, value_name = "BIN")]
        bin: Option<String>,
    },

    /// When the workers catch up with each job queue, and how many it takes.
    ///
    /// Reads the Postgres job table (`jobs.backend = "postgres"`): the jobs
    /// that wait and run now, and from the finished ones how long each job
    /// takes and how many new ones come. Then it plays the queues forward by
    /// the rules of the job runtime: queue order, weights, caps, reserved
    /// slots, pins and concurrency limits. It changes nothing.
    ///
    /// Exits 3 when a queue does not catch up within `--within`, and names the
    /// number of workers that would be enough.
    ///
    /// # Examples
    ///
    ///   autumn jobs forecast
    ///   autumn jobs forecast --within 30m --replicas 3
    ///   autumn jobs forecast --workers 8
    #[command(verbatim_doc_comment)]
    Forecast {
        /// Workers in each process [default: `jobs.workers`]
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(u16).range(1..=1024))]
        workers: Option<u16>,
        /// Processes that run workers [default: as many as the running jobs
        /// need]
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(u16).range(1..=1024))]
        replicas: Option<u16>,
        /// The time each queue has to catch up
        #[arg(long, value_name = "DURATION", default_value = "1d", value_parser = forecast::parse_length)]
        within: Duration,
        /// How far back run times and new jobs are measured
        #[arg(long, value_name = "DURATION", default_value = "1d", value_parser = forecast::parse_length)]
        history: Duration,
        /// The time one job takes, in place of the measured one (repeatable)
        #[arg(long = "run-time", value_name = "JOB=DURATION", value_parser = forecast::parse_run_time)]
        run_times: Vec<(String, Duration)>,
    },
}

/// Subcommands for `autumn capsule`.
#[derive(Subcommand, Clone, Debug, PartialEq, Eq)]
pub enum CapsuleCommands {
    /// Convert one capsule into a committed regression test.
    ///
    /// Copies the capsule's bytes verbatim into `<tests-dir>/capsules/` — so
    /// whatever redaction removed stays removed — writes a `#[tokio::test]`
    /// beside it in `<tests-dir>/integration/`, registers both in that
    /// directory's `mod.rs`, and scaffolds the shared router hook the first
    /// time. The generated test runs under plain `cargo test` with no network,
    /// database or queue.
    Test {
        /// Path to the capsule JSON file to convert.
        #[arg(value_name = "CAPSULE")]
        capsule: String,
        /// Name for the generated test and fixture. Defaults to a slug of the
        /// capsule's id.
        #[arg(long, value_name = "NAME")]
        name: Option<String>,
        /// The crate's tests directory.
        #[arg(long, value_name = "DIR", default_value = "tests")]
        tests_dir: String,
        /// Overwrite an existing fixture and test of the same name.
        #[arg(long)]
        force: bool,
    },
    /// Replay the whole committed corpus.
    ///
    /// First checks every committed capsule is still readable and replayable by
    /// this build — the question an Autumn upgrade raises — then runs the
    /// generated tests with `cargo test capsule_`. An empty corpus is reported
    /// as a failure, never as a pass.
    Verify {
        /// Directory holding the committed capsules.
        #[arg(long, value_name = "DIR", default_value = "tests/capsules")]
        dir: String,
        /// Report on the corpus without running the generated tests.
        #[arg(long)]
        check_only: bool,
    },
}

/// `autumn edge` subcommands.
#[derive(Subcommand)]
pub enum EdgeCommands {
    /// Run an edge node: the capsule in front of a remote origin.
    ///
    /// The node serves each request the capsule can serve. It sends every
    /// other request (writes, declines, capsule errors) to the origin and
    /// returns the origin's response. Run it near your users. Keep the
    /// origin where it is. You write no glue code.
    ///
    /// At start, the node copies the origin's static security and CSP
    /// headers from `GET <probe-path>`, so both lanes send the same headers.
    /// Set a CORS policy that is the same for every route with
    /// `--response-header`.
    /// It stops on Ctrl-C or SIGTERM.
    ///
    /// # Examples
    ///
    ///   autumn edge serve --origin https://origin.example.com
    ///   autumn edge serve --origin http://10.0.0.5:3000 --listen 0.0.0.0:8787 --kv kv.json
    #[allow(clippy::doc_markdown)]
    #[command(verbatim_doc_comment)]
    Serve {
        /// The capsule that `autumn build` wrote.
        #[arg(
            long,
            value_name = "WASM",
            default_value = "target/wasm32-wasip1/release/edge-capsule.wasm"
        )]
        capsule: String,
        /// The origin base URL, for example `https://origin.example.com`.
        #[arg(long, value_name = "URL")]
        origin: String,
        /// The address to listen on.
        #[arg(long, value_name = "ADDR", default_value = "127.0.0.1:8787")]
        listen: String,
        /// A JSON file with one object of string values. It gives the `kv`
        /// capability. Without it, a `needs(kv)` route goes to the origin.
        #[arg(long, value_name = "FILE")]
        kv: Option<String>,
        /// The origin path for the header requests at start.
        #[arg(long, value_name = "PATH", default_value = "/")]
        probe_path: String,
        /// Do not send the header requests at start.
        #[arg(long)]
        no_probe: bool,
        /// Also set this header on each edge response. Repeat it.
        #[arg(long = "response-header", value_name = "NAME: VALUE")]
        response_headers: Vec<String>,
        /// Keep the `x-forwarded-*` headers from this peer (an address or a
        /// CIDR range), for example your TLS terminator. Repeat it.
        #[arg(long = "trusted-proxy", value_name = "IP|CIDR")]
        trusted_proxies: Vec<String>,
        /// Do not write a line for each request.
        #[arg(long)]
        quiet: bool,
    },
    /// Write a deployable edge bundle for a web-standard runtime (ADR-0024).
    ///
    /// The bundle is the capsule, Autumn's JavaScript edge host and an entry
    /// module for the platform. It needs no vendor SDK. The platform's own
    /// CLI deploys it. The capsule serves each GET/HEAD it can; every other
    /// request goes to the origin unchanged.
    ///
    /// Every bundle rewrites the capsule, the host and the entry. The
    /// platform config (`wrangler.toml`) is written once and then kept, so
    /// a KV namespace id or a route added to it survives.
    ///
    /// # Examples
    ///
    ///   autumn build
    ///   autumn edge bundle --target cloudflare --origin https://origin.example.com
    ///   cd edge/cloudflare && npx wrangler deploy
    #[allow(clippy::doc_markdown)]
    #[command(verbatim_doc_comment)]
    Bundle {
        /// The platform to bundle for.
        #[arg(long, value_enum, default_value = "cloudflare")]
        target: edge_bundle::BundleTarget,
        /// The capsule that `autumn build` wrote.
        #[arg(
            long,
            value_name = "WASM",
            default_value = "target/wasm32-wasip1/release/edge-capsule.wasm"
        )]
        capsule: String,
        /// The origin base URL. Required for a new bundle; it goes into the
        /// platform config, which later bundles keep.
        #[arg(long, value_name = "URL")]
        origin: Option<String>,
        /// The directory to write.
        #[arg(long, value_name = "DIR", default_value = "edge/cloudflare")]
        out: String,
        /// The Worker name for a new config. Defaults to `<package>-edge`.
        #[arg(long, value_name = "NAME")]
        name: Option<String>,
        /// Also set this header on each edge response. Repeat it.
        #[arg(long = "response-header", value_name = "NAME: VALUE")]
        response_headers: Vec<String>,
        /// The origin path the Worker reads the static security headers
        /// from, once per isolate.
        #[arg(long, value_name = "PATH", default_value = "/")]
        probe_path: String,
        /// Do not read the origin's static headers.
        #[arg(long)]
        no_probe: bool,
        /// Where `needs(kv)` routes read: a Workers KV namespace, or a
        /// SQLite-backed Durable Object per shard that the origin publishes
        /// into (ADR-0058).
        #[arg(long, value_enum, default_value = "kv")]
        store: edge_bundle::EdgeStore,
        /// With `--store durable-object`: one object per subdomain tenant
        /// (the default), or one for the whole app.
        #[arg(long, value_enum)]
        shard: Option<edge_bundle::EdgeShard>,
        /// With `--shard subdomain`: the `tenancy.base_domain` of the app.
        #[arg(long, value_name = "DOMAIN")]
        base_domain: Option<String>,
        /// With `--store durable-object`: give `needs(identity)` routes the
        /// session record the origin publishes into the store (ADR-0058).
        #[arg(long, value_enum)]
        identity: Option<edge_bundle::EdgeIdentitySource>,
        /// With `--identity session`: the `session.cookie_name` of the app.
        /// Defaults to `autumn.sid`.
        #[arg(long, value_name = "NAME")]
        session_cookie: Option<String>,
    },
    /// Measure time to first byte at the edge node and at the origin.
    ///
    /// Sends the same GETs to both, compares the bytes of each pair, and
    /// reports the median and p90 TTFB of each side. Run it from a client
    /// far from the origin.
    ///
    /// Exit codes: 0 pass, 1 a divergence or a reduction below
    /// `--min-reduction`, 2 an error.
    ///
    /// # Examples
    ///
    ///   autumn edge ttfb --edge https://edge.example.com --origin https://origin.example.com --path /greet/ada
    #[allow(clippy::doc_markdown)]
    #[command(verbatim_doc_comment)]
    Ttfb {
        /// The edge node base URL.
        #[arg(long, value_name = "URL")]
        edge: String,
        /// The origin base URL.
        #[arg(long, value_name = "URL")]
        origin: String,
        /// A path to request, with a leading `/`. Repeat it.
        #[arg(long = "path", value_name = "PATH", required = true)]
        paths: Vec<String>,
        /// How many times to request each path.
        #[arg(long, value_name = "N", default_value_t = 100)]
        rounds: usize,
        /// The lowest median TTFB reduction, in percent, that passes.
        #[arg(
            long,
            value_name = "PERCENT",
            default_value_t = 50.0,
            allow_negative_numbers = true,
            value_parser = edge::parse_percent
        )]
        min_reduction: f64,
        /// Check the bytes only. Do not fail on the TTFB reduction. Use it
        /// when the client is near the origin, for example in CI.
        #[arg(long)]
        divergence_only: bool,
    },
}
