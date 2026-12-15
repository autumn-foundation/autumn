//! `cargo xtask edge <step>`: the scripted steps of the `edge-conformance`
//! job of `ci.yml` (#1790).
//!
//! The steps run in order on one runner. `serve` starts the origin app and
//! leaves it running, and the `workerd` steps reuse it. The capsule and the
//! `autumn` binary are in the workspace target dir, where the build steps
//! put them.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::ValueEnum;
use regex::Regex;
use smop::sh;

use crate::http::{self, Request, Response};
use crate::journey::{child, read_or_empty, wait_until};

/// One step of the job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Step {
    /// Nothing native may reach the capsule.
    NativeFree,
    /// `autumn build --edge` emits the capsule.
    Build,
    /// `autumn build --embed --edge` emits the capsule.
    BuildEmbed,
    /// `autumn edge serve` and `autumn edge ttfb`, end to end.
    Serve,
    /// `autumn edge bundle` runs in workerd.
    Workerd,
    /// `autumn edge bundle --store durable-object` runs in workerd.
    WorkerdDo,
}

/// The pinned wrangler that runs workerd.
pub const WRANGLER: &str = "wrangler@4.152.0";

/// The origin app's address.
const ORIGIN: &str = "127.0.0.1:3000";

/// How long a server has to answer for the first time.
const BOOT: Duration = Duration::from_mins(2);

/// The paths of the job.
#[derive(Debug, Clone)]
pub struct Paths {
    /// `examples/edge-greeting`.
    pub app: PathBuf,
    /// The workspace target dir.
    pub target: PathBuf,
    /// Where a bundle goes: `RUNNER_TEMP` in CI.
    pub temp: PathBuf,
}

impl Paths {
    fn from_root(root: &Path, temp: PathBuf) -> Self {
        Self {
            app: root.join("examples/edge-greeting"),
            target: root.join("target"),
            temp,
        }
    }

    /// The capsule that `autumn build --edge` writes.
    #[must_use]
    pub fn capsule(&self) -> PathBuf {
        self.target.join("wasm32-wasip1/release/edge-capsule.wasm")
    }

    /// A binary of the debug profile.
    #[must_use]
    pub fn debug(&self, name: &str) -> PathBuf {
        self.target.join("debug").join(name)
    }
}

/// Run one step.
///
/// # Errors
///
/// Returns an error naming the check that does not hold.
pub fn edge(step: Step) -> Result<ExitCode> {
    let temp = std::env::var_os("RUNNER_TEMP").map_or_else(std::env::temp_dir, PathBuf::from);
    let paths = Paths::from_root(crate::repo_root(), temp);
    let result = match step {
        Step::NativeFree => native_free(),
        Step::Build => build(&paths, false),
        Step::BuildEmbed => build(&paths, true),
        Step::Serve => serve(&paths),
        Step::Workerd => workerd(&paths),
        Step::WorkerdDo => workerd_do(&paths),
    };
    if let Err(error) = &result {
        println!("::error::{error}");
    }
    result.map(|()| ExitCode::SUCCESS)
}

/// The lines of a `cargo tree` that name a native runtime or autumn-web,
/// in any case.
#[must_use]
pub fn native_lines(tree: &str) -> Vec<&str> {
    let native = Regex::new("(?i)tokio|hyper|mio|autumn-web").ok();
    tree.lines()
        .filter(|line| native.as_ref().is_some_and(|re| re.is_match(line)))
        .collect()
}

fn native_free() -> Result<()> {
    let tree = sh::cmd("cargo")
        .args([
            "tree",
            "-p",
            "edge-greeting",
            "--target",
            "wasm32-wasip1",
            "--edges",
            "normal",
        ])
        .echo()
        .output()?;
    let native = native_lines(&tree);
    if !native.is_empty() {
        bail!(
            "the capsule's wasm32-wasip1 graph must contain no native runtime and no autumn-web:\n{}",
            native.join("\n")
        );
    }
    Ok(())
}

/// `autumn build --debug [--embed] --edge` emits a non-empty capsule.
fn build(paths: &Paths, embed: bool) -> Result<()> {
    let capsule = paths.capsule();
    if embed {
        // The plain build left a capsule: the check must see a new one.
        let _ = std::fs::remove_file(&capsule);
    }
    let mut args = vec!["run", "-q", "-p", "autumn-cli", "--bin", "autumn", "--"];
    args.extend(if embed {
        ["build", "--debug", "--embed", "--edge"].as_slice()
    } else {
        ["build", "--debug", "--edge"].as_slice()
    });
    run(
        child("cargo").args(&args).current_dir(&paths.app),
        "autumn build",
    )?;
    check_capsule(&capsule)
}

/// The capsule exists and is not empty.
fn check_capsule(capsule: &Path) -> Result<()> {
    let size = std::fs::metadata(capsule).map_or(0, |meta| meta.len());
    if size == 0 {
        bail!("autumn build wrote no capsule at {}", capsule.display());
    }
    println!("{} ({size} bytes)", capsule.display());
    Ok(())
}

fn run(cmd: &mut Command, what: &str) -> Result<()> {
    let status = cmd.status().with_context(|| format!("starting {what}"))?;
    if !status.success() {
        bail!("{what} failed with {status}");
    }
    Ok(())
}

/// Start `cmd` in the background, with its output in `log`. The process
/// outlives this step: a later step uses it, and the job ends it.
fn start(cmd: &mut Command, log: &Path, what: &str) -> Result<()> {
    let out = File::create(log).with_context(|| format!("creating {}", log.display()))?;
    cmd.stdout(out.try_clone()?)
        .stderr(out)
        .stdin(Stdio::null())
        .spawn()
        .with_context(|| format!("starting {what}"))?;
    Ok(())
}

/// GET `path` until the server answers with a success, for up to `limit`.
///
/// # Errors
///
/// Returns an error when it never answers.
pub fn wait_for(endpoint: &str, path: &str, limit: Duration) -> Result<()> {
    wait_until(
        limit,
        Duration::from_secs(1),
        &format!("{endpoint}{path}"),
        || {
            Ok(
                http::send(endpoint, &Request::get(path), Duration::from_secs(5))
                    .is_ok_and(|reply| (200..300).contains(&reply.status)),
            )
        },
    )
}

/// Start the origin app, unless it already answers.
fn ensure_origin(paths: &Paths) -> Result<()> {
    if wait_for(ORIGIN, "/greet/ci", Duration::ZERO).is_ok() {
        return Ok(());
    }
    start(
        child(paths.debug("edge-greeting")).current_dir(&paths.app),
        &paths.temp.join("edge-greeting.log"),
        "the origin app",
    )?;
    wait_for(ORIGIN, "/greet/ci", BOOT)
}

/// The number of times `log` records an edge-served `GET path` with 200.
#[must_use]
pub fn edge_served(log: &str, path: &str) -> usize {
    let prefix = format!("GET {path} 200 edge ");
    log.lines().filter(|line| line.starts_with(&prefix)).count()
}

/// The paths that `ttfb` probes, and the paths the edge must serve.
const TTFB_PATHS: [&str; 3] = ["/greet/ada", "/stats?tag=one&tag=two", "/stats/count"];

/// How many rounds `ttfb` runs.
const ROUNDS: usize = 20;

/// Each of `paths` was served by the edge `ROUNDS` times or more.
///
/// # Errors
///
/// Returns an error naming the first path that was not.
pub fn grade_served(log: &str, paths: &[&str]) -> Result<()> {
    for path in paths {
        if edge_served(log, path) < ROUNDS {
            bail!("the capsule did not serve GET {path}:\n{log}");
        }
    }
    Ok(())
}

/// `autumn edge serve` in front of the origin, then `autumn edge ttfb`.
fn serve(paths: &Paths) -> Result<()> {
    run(
        child("cargo").args([
            "build",
            "-q",
            "-p",
            "edge-greeting",
            "--bin",
            "edge-greeting",
        ]),
        "building the origin app",
    )?;
    ensure_origin(paths)?;
    let edge = "127.0.0.1:8787";
    let log = paths.app.join("edge-node.log");
    let capsule = paths.capsule();
    start(
        child(paths.debug("autumn"))
            .args(["edge", "serve", "--capsule"])
            .arg(&capsule)
            .args(["--origin", "http://127.0.0.1:3000", "--listen", edge])
            .args(["--response-header", "access-control-allow-origin: *"])
            .current_dir(&paths.app),
        &log,
        "autumn edge serve",
    )?;
    wait_for(edge, "/greet/ci", BOOT)?;
    let rounds = ROUNDS.to_string();
    let mut ttfb = child(paths.debug("autumn"));
    ttfb.args(["edge", "ttfb", "--divergence-only", "--rounds", &rounds])
        .args([
            "--edge",
            "http://127.0.0.1:8787",
            "--origin",
            "http://127.0.0.1:3000",
        ])
        .current_dir(&paths.app);
    for path in TTFB_PATHS {
        ttfb.args(["--path", path]);
    }
    run(&mut ttfb, "autumn edge ttfb")?;
    // The log records the path without its query.
    grade_served(
        &read_or_empty(&log),
        &["/greet/ada", "/stats", "/stats/count"],
    )
}

/// Which side answered: the origin sets `x-request-id`, the edge does not.
#[must_use]
pub fn lane(reply: &Response) -> &'static str {
    if reply.header("x-request-id").is_some() {
        "origin"
    } else {
        "edge"
    }
}

/// One request to a bundle, and what it must get back.
#[derive(Debug, Clone, Copy)]
pub struct Probe {
    /// The method.
    pub method: &'static str,
    /// The path and query.
    pub path: &'static str,
    /// The request body.
    pub body: &'static str,
    /// The status it must get.
    pub status: u16,
    /// Text the body must contain.
    pub contains: &'static str,
    /// `edge` or `origin`.
    pub lane: &'static str,
}

const fn get(path: &'static str, status: u16, contains: &'static str, lane: &'static str) -> Probe {
    Probe {
        method: "GET",
        path,
        body: "",
        status,
        contains,
        lane,
    }
}

/// The probes of the KV bundle: edge routes, a KV read, and the routes
/// that fall through to the origin.
pub const BUNDLE_PROBES: [Probe; 6] = [
    get("/greet/ada", 200, "Hello, ada!", "edge"),
    get(
        "/stats?tag=one&tag=two",
        200,
        "tags=[tag=one tag=two]",
        "edge",
    ),
    get("/note/greeting", 200, "from workers kv", "edge"),
    get("/nope", 404, "", "origin"),
    get("/boom", 500, "", "origin"),
    Probe {
        method: "POST",
        path: "/feedback",
        body: "msg=hi",
        status: 200,
        contains: "",
        lane: "origin",
    },
];

/// Send `probe` to `endpoint` and grade the reply.
///
/// # Errors
///
/// Returns an error naming what the reply got wrong.
pub fn check(endpoint: &str, probe: &Probe) -> Result<()> {
    let mut request = Request::get(probe.path);
    request.method = probe.method;
    request.body = probe.body.as_bytes();
    if !probe.body.is_empty() {
        request.headers.push((
            "Content-Type",
            "application/x-www-form-urlencoded".to_owned(),
        ));
    }
    let reply = http::send(endpoint, &request, Duration::from_secs(30))?;
    let (status, side, text) = (reply.status, lane(&reply), reply.text());
    if status != probe.status || !text.contains(probe.contains) || side != probe.lane {
        bail!(
            "{}: wanted {} from the {} lane containing '{}', got {status} from {side}:\n{}\n{text}",
            probe.path,
            probe.status,
            probe.lane,
            probe.contains,
            reply.head
        );
    }
    Ok(())
}

/// Every KV bundle probe, then the security headers at the edge.
///
/// # Errors
///
/// Returns an error naming the first check that does not hold.
pub fn check_bundle(endpoint: &str) -> Result<()> {
    for probe in &BUNDLE_PROBES {
        check(endpoint, probe)?;
    }
    let reply = http::send(
        endpoint,
        &Request::get("/greet/ada"),
        Duration::from_secs(30),
    )?;
    if !reply
        .header("x-frame-options")
        .is_some_and(|value| value.eq_ignore_ascii_case("DENY"))
    {
        bail!(
            "the probed security headers are missing at the edge:\n{}",
            reply.head
        );
    }
    Ok(())
}

/// `npx --yes <wrangler> <args>` in `dir`.
fn wrangler(dir: &Path) -> Command {
    let mut cmd = child("npx");
    cmd.args(["--yes", WRANGLER]).current_dir(dir);
    cmd
}

/// `autumn edge bundle` with the given extra arguments, into `out`.
fn bundle(paths: &Paths, out: &Path, extra: &[&str]) -> Result<()> {
    run(
        child(paths.debug("autumn"))
            .args(["edge", "bundle", "--capsule"])
            .arg(paths.capsule())
            .args(["--origin", "http://127.0.0.1:3000", "--out"])
            .arg(out)
            .args(extra)
            .current_dir(&paths.app),
        "autumn edge bundle",
    )
}

/// Start `wrangler dev` on `port` in `out`, and wait for it.
fn wrangler_dev(out: &Path, port: &str) -> Result<String> {
    let log = out.join("wrangler.log");
    start(
        wrangler(out).args(["dev", "--port", port, "--ip", "127.0.0.1"]),
        &log,
        "wrangler dev",
    )?;
    let endpoint = format!("127.0.0.1:{port}");
    wait_for(&endpoint, "/greet/ci", BOOT).inspect_err(|_| {
        println!("{}", read_or_empty(&log));
    })?;
    Ok(endpoint)
}

/// The KV bundle in Cloudflare's runtime.
fn workerd(paths: &Paths) -> Result<()> {
    ensure_origin(paths)?;
    let out = paths.temp.join("edge-bundle");
    bundle(
        paths,
        &out,
        &["--response-header", "access-control-allow-origin: *"],
    )?;
    crate::journey::append(
        &out.join("wrangler.toml"),
        "\n[[kv_namespaces]]\nbinding = \"EDGE_KV\"\nid = \"ci\"\n",
    )?;
    run(
        wrangler(&out).args([
            "kv",
            "key",
            "put",
            "--local",
            "--binding",
            "EDGE_KV",
            "greeting",
            "from workers kv",
        ]),
        "wrangler kv key put",
    )?;
    let endpoint = wrangler_dev(&out, "8788")?;
    check_bundle(&endpoint).inspect_err(|_| {
        println!("{}", read_or_empty(&out.join("wrangler.log")));
    })
}

/// Standard base64 with padding.
#[must_use]
pub fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for (index, shift) in [18, 12, 6, 0].into_iter().enumerate() {
            if index <= chunk.len() {
                out.push(char::from(ALPHABET[((n >> shift) & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// HMAC-SHA256 of `message` under `key`, as lowercase hex, from
/// `openssl dgst`. The xtask keeps to the `sh` and `fs` parts of smop, so
/// it links no hash crate.
///
/// # Errors
///
/// Returns an error when openssl fails or prints no digest.
pub fn hmac_sha256(key: &str, message: &str) -> Result<String> {
    let out = sh::cmd("openssl")
        .args(["dgst", "-sha256", "-hmac", key, "-hex"])
        .stdin(message)
        .quiet()
        .output()?;
    let digest = out.split_whitespace().last().unwrap_or_default();
    if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("openssl printed no SHA-256 digest: {out}");
    }
    Ok(digest.to_ascii_lowercase())
}

/// The publish body of one `greeting` entry for shard `acme`.
#[must_use]
pub fn publish_body(version: u64, value: &str) -> String {
    format!(
        r#"{{"shard":"acme","version":{version},"entries":[{{"key":"greeting","value_b64":"{}"}}]}}"#,
        base64(value.as_bytes())
    )
}

/// POST a signed publish. Returns the status and the reply text.
///
/// # Errors
///
/// Returns an error when the request fails.
pub fn publish(endpoint: &str, body: &str, secret: &str, now: u64) -> Result<(u16, String)> {
    let signature = hmac_sha256(secret, &format!("{now}.{body}"))?;
    let mut request = Request::get("/__autumn/edge/publish");
    request.method = "POST";
    request.body = body.as_bytes();
    request
        .headers
        .push(("x-autumn-edge-timestamp", now.to_string()));
    request
        .headers
        .push(("x-autumn-edge-signature", format!("v1={signature}")));
    let reply = http::send(endpoint, &request, Duration::from_secs(30))?;
    Ok((reply.status, reply.text()))
}

/// GET `/note/greeting` as `host`: the lane, a space, and the body.
///
/// # Errors
///
/// Returns an error when the request fails.
pub fn note(endpoint: &str, host: &str) -> Result<String> {
    let port = endpoint.rsplit(':').next().unwrap_or_default();
    let host = format!("{host}:{port}");
    let mut request = Request::get("/note/greeting");
    request.host = Some(&host);
    let reply = http::send(endpoint, &request, Duration::from_secs(30))?;
    // The shell form read the body with `$(cat ...)`, which drops the
    // trailing newlines.
    Ok(format!(
        "{} {}",
        lane(&reply),
        reply.text().trim_end_matches('\n')
    ))
}

/// The publish and tenant checks of the Durable Object bundle.
///
/// # Errors
///
/// Returns an error naming the first check that does not hold.
pub fn check_durable_object(endpoint: &str, secret: &str, now: u64) -> Result<()> {
    let note_body = publish_body(2, "acme note");
    let (status, _) = publish(endpoint, &note_body, "wrong-secret", now)?;
    if status != 401 {
        bail!("a bad signature was taken ({status})");
    }
    let (status, text) = publish(endpoint, &note_body, secret, now)?;
    if status != 200 {
        bail!("a signed publish was refused ({status}): {text}");
    }
    if !text.contains(r#""written":1"#) {
        bail!("the publish wrote nothing: {text}");
    }
    let (status, text) = publish(endpoint, &publish_body(1, "older"), secret, now)?;
    if status != 200 {
        bail!("an older publish was refused ({status}): {text}");
    }
    if !text.contains(r#""stale":1"#) {
        bail!("an older publish was not skipped: {text}");
    }
    let acme = note(endpoint, "acme.localhost")?;
    if acme != "edge greeting: acme note" {
        bail!("acme: {acme}");
    }
    let globex = note(endpoint, "globex.localhost")?;
    if globex != "edge greeting: (not cached at this replica)" {
        bail!("globex: {globex}");
    }
    let none = note(endpoint, "localhost")?;
    if !none.starts_with("origin") {
        bail!("no tenant: {none}");
    }
    Ok(())
}

/// The Durable Object bundle in Cloudflare's runtime: signed publishes,
/// a stale publish, and tenant routing by host.
fn workerd_do(paths: &Paths) -> Result<()> {
    ensure_origin(paths)?;
    let out = paths.temp.join("edge-bundle-do");
    bundle(paths, &out, &["--store", "durable-object"])?;
    let secret = "ci-publish-secret";
    std::fs::write(
        out.join(".dev.vars"),
        format!("EDGE_PUBLISH_SECRET={secret}\n"),
    )?;
    let endpoint = wrangler_dev(&out, "8789")?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_secs();
    check_durable_object(&endpoint, secret, now).inspect_err(|_| {
        println!("{}", read_or_empty(&out.join("wrangler.log")));
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::test_server::{reply, serve};

    #[test]
    fn native_lines_match_in_any_case() {
        let tree = "edge-greeting v0.1.0\n├── Tokio v1\n├── serde v1\n└── autumn-web v0.11\n";
        assert_eq!(native_lines(tree), ["├── Tokio v1", "└── autumn-web v0.11"]);
        assert!(native_lines("edge-greeting v0.1.0\nserde v1\n").is_empty());
    }

    #[test]
    fn the_served_grade_counts_edge_lines_per_path() {
        let mut log = String::new();
        for _ in 0..ROUNDS {
            log.push_str("GET /greet/ada 200 edge 1ms\nGET /stats 200 edge 1ms\n");
        }
        log.push_str("GET /greet/ada 200 origin 1ms\n");
        assert_eq!(edge_served(&log, "/greet/ada"), ROUNDS);
        grade_served(&log, &["/greet/ada", "/stats"]).expect("both served");
        let error = grade_served(&log, &["/stats/count"]).expect_err("never served");
        assert!(error.to_string().contains("GET /stats/count"), "{error}");
    }

    #[test]
    fn base64_matches_known_vectors() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"acme note"), "YWNtZSBub3Rl");
        assert_eq!(
            publish_body(2, "acme note"),
            r#"{"shard":"acme","version":2,"entries":[{"key":"greeting","value_b64":"YWNtZSBub3Rl"}]}"#
        );
    }

    /// A fake bundle: the edge lane answers its routes, the origin lane
    /// sets `x-request-id`.
    fn fake_bundle(security: &'static str) -> String {
        serve(move |request| {
            let line = request.lines().next().unwrap_or_default().to_owned();
            let origin = "x-request-id: 1\r\n";
            match line.split_whitespace().take(2).collect::<Vec<_>>()[..] {
                ["GET", "/greet/ci" | "/greet/ada"] => reply(200, security, "Hello, ada!"),
                ["GET", "/stats?tag=one&tag=two"] => reply(200, "", "tags=[tag=one tag=two]"),
                ["GET", "/note/greeting"] => reply(200, "", "from workers kv"),
                ["GET", "/boom"] => reply(500, origin, ""),
                ["POST", "/feedback"] if request.ends_with("msg=hi") => reply(200, origin, "ok"),
                _ => reply(404, origin, ""),
            }
        })
    }

    #[test]
    fn the_bundle_probes_grade_status_body_and_lane() {
        check_bundle(&fake_bundle("X-Frame-Options: deny\r\n")).expect("all hold");
        let error = check_bundle(&fake_bundle("")).expect_err("no security header");
        assert!(error.to_string().contains("security headers"), "{error}");
        let endpoint = fake_bundle("");
        let wrong = Probe {
            lane: "origin",
            ..BUNDLE_PROBES[0]
        };
        let error = check(&endpoint, &wrong).expect_err("wrong lane");
        assert!(error.to_string().contains("got 200 from edge"), "{error}");
        wait_for(&endpoint, "/greet/ci", Duration::ZERO).expect("it answers");
        assert!(wait_for(&endpoint, "/nope", Duration::ZERO).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn hmac_matches_rfc_4231() {
        // Test case 2.
        assert_eq!(
            hmac_sha256("Jefe", "what do ya want for nothing?").expect("openssl"),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }

    /// A fake Durable Object bundle that checks the signature with `secret`.
    fn fake_durable_object(secret: &'static str, cached: &'static str) -> String {
        serve(move |request| {
            let (head, body) = request.split_once("\r\n\r\n").unwrap_or_default();
            let header = |name: &str| {
                head.lines()
                    .find_map(|l| l.strip_prefix(&format!("{name}: ")))
                    .unwrap_or_default()
                    .to_owned()
            };
            if head.starts_with("POST /__autumn/edge/publish") {
                let ts = header("x-autumn-edge-timestamp");
                let want = hmac_sha256(secret, &format!("{ts}.{body}")).unwrap_or_default();
                if header("x-autumn-edge-signature") != format!("v1={want}") {
                    return reply(401, "", "");
                }
                let text = if body.contains(r#""version":1"#) {
                    r#"{"written":0,"stale":1}"#
                } else {
                    r#"{"written":1,"stale":0}"#
                };
                return reply(200, "", text);
            }
            match header("Host").split(':').next().unwrap_or_default() {
                "acme.localhost" => reply(200, "", cached),
                "globex.localhost" => reply(200, "", "greeting: (not cached at this replica)"),
                _ => reply(200, "x-request-id: 1\r\n", "origin page"),
            }
        })
    }

    #[cfg(unix)]
    #[test]
    fn the_durable_object_checks_sign_publish_and_route_by_host() {
        let endpoint = fake_durable_object("s3cret", "greeting: acme note");
        check_durable_object(&endpoint, "s3cret", 1_700_000_000).expect("all hold");
        let error = check_durable_object(&endpoint, "wrong-secret", 1).expect_err("refused");
        assert!(
            error.to_string().contains("signed publish was refused"),
            "{error}"
        );
        let stale = fake_durable_object("s3cret", "greeting: old");
        let error = check_durable_object(&stale, "s3cret", 1).expect_err("wrong note");
        assert!(error.to_string().starts_with("acme:"), "{error}");
    }

    #[test]
    fn the_paths_and_the_capsule_check() {
        let dir = smop::fs::temp_dir().expect("temp dir");
        let paths = Paths::from_root(dir.path(), dir.path().join("tmp"));
        assert!(
            paths
                .capsule()
                .ends_with("target/wasm32-wasip1/release/edge-capsule.wasm")
        );
        assert_eq!(
            paths.debug("autumn"),
            dir.path().join("target/debug/autumn")
        );
        assert!(check_capsule(&paths.capsule()).is_err());
        std::fs::create_dir_all(paths.capsule().parent().expect("parent")).expect("mkdir");
        std::fs::write(paths.capsule(), "").expect("write");
        assert!(check_capsule(&paths.capsule()).is_err());
        std::fs::write(paths.capsule(), "\0asm").expect("write");
        check_capsule(&paths.capsule()).expect("a capsule");
    }

    #[test]
    fn ci_runs_every_step() {
        let ci = std::fs::read_to_string(crate::repo_root().join(".github/workflows/ci.yml"))
            .expect("read ci.yml")
            .replace("\r\n", "\n");
        for step in Step::value_variants() {
            let name = step.to_possible_value().expect("a name");
            let line = format!("run: cargo xtask edge {}\n", name.get_name());
            assert!(ci.contains(&line), "ci.yml has no `{}`", line.trim());
        }
    }
}
