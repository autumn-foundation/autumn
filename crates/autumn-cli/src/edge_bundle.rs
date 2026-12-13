//! `autumn edge bundle` (ADR-0024): a deployable edge bundle.
//!
//! The bundle is the capsule, the web-standard JS host
//! (`autumn_edge::js::HOST`) and a generated entry module for one platform.
//! Nothing in it is a vendor SDK: the entry is the platform's handler
//! signature, and the config file is the platform's own. The platform's CLI
//! deploys it (`wrangler deploy` for Cloudflare).
//!
//! The entry, the host and the capsule are build outputs: every bundle
//! rewrites them. The config file is the author's: it is written once, so
//! a KV namespace id or a route added to it survives the next bundle.

// This module still calls `process::exit`. Return errors to `main` instead,
// then remove this line.
#![allow(clippy::exit)]

use std::path::{Path, PathBuf};

use autumn_edge::host::EdgeArtifact;
use autumn_edge::js;

/// Why `autumn edge bundle` wrote no bundle. The message names the flag or
/// the file and what to do.
#[derive(Debug, thiserror::Error)]
pub enum BundleError {
    /// The capsule file cannot be read.
    #[error(
        "cannot read the capsule `{capsule}`: {source}\n  Run `autumn build` first, or give the path with --capsule."
    )]
    ReadCapsule {
        /// The `--capsule` path.
        capsule: String,
        /// The read failure.
        source: std::io::Error,
    },
    /// The file is not a wasm capsule.
    #[error("`{capsule}` is not a capsule: {reason}")]
    NotCapsule {
        /// The `--capsule` path.
        capsule: String,
        /// What the capsule check found.
        reason: String,
    },
    /// The capsule imports what the JS host does not provide.
    #[error("`{capsule}` imports what the edge host does not provide: {}\n  A capsule gets stdio, the clock and entropy, and nothing else (no filesystem, no sockets). Remove the code that needs it from the edge-safe module.", missing.join(", "))]
    UnprovidedImports {
        /// The `--capsule` path.
        capsule: String,
        /// The imports the host does not provide.
        missing: Vec<String>,
    },
    /// `--origin` has no `http://` or `https://`.
    #[error("--origin `{raw}` must start with http:// or https://")]
    OriginScheme {
        /// The flag value.
        raw: String,
    },
    /// `--origin` is not a base URL.
    #[error("--origin `{raw}` must be a base URL: a host and an optional path, no query")]
    OriginNotBase {
        /// The flag value.
        raw: String,
    },
    /// A `--response-header` the parser refuses.
    #[error("--response-header: {reason}")]
    ResponseHeader {
        /// What the parser found.
        reason: String,
    },
    /// A `--response-header` value that is not visible ASCII.
    #[error("--response-header `{raw}`: the value must be visible ASCII")]
    HeaderNotAscii {
        /// The flag value.
        raw: String,
    },
    /// `--probe-path` does not start with `/`.
    #[error("--probe-path `{path}` must start with `/`")]
    ProbePath {
        /// The flag value.
        path: String,
    },
    /// `--shard` without `--store durable-object`.
    #[error("--shard needs --store durable-object")]
    ShardNeedsStore,
    /// `--base-domain` without `--shard subdomain`.
    #[error("--base-domain needs --shard subdomain")]
    BaseDomainNeedsShard,
    /// `--identity` without `--store durable-object`.
    #[error("--identity needs --store durable-object")]
    IdentityNeedsStore,
    /// `--session-cookie` without `--identity session`.
    #[error("--session-cookie needs --identity session")]
    SessionCookieNeedsIdentity,
    /// `--session-cookie` is not a cookie name.
    #[error(
        "--session-cookie `{raw}` is not a cookie name: use letters, digits and `.`, `_` or `-`"
    )]
    SessionCookie {
        /// The flag value.
        raw: String,
    },
    /// `--base-domain` is not a DNS name.
    #[error("--base-domain `{raw}` is not a domain name such as `example.com`")]
    BaseDomain {
        /// The flag value.
        raw: String,
    },
    /// A new config needs `--origin`.
    #[error("--origin is required for a new bundle: it becomes {ORIGIN_VAR} in `{}`", config.display())]
    MissingOrigin {
        /// The config file the bundle would write.
        config: PathBuf,
    },
    /// `--name` is not a Worker name.
    #[error(
        "--name `{raw}` is not a Worker name: use lowercase letters, digits and `-` (at most 63)"
    )]
    WorkerName {
        /// The flag value.
        raw: String,
    },
    /// The output directory cannot be made.
    #[error("cannot create `{}`: {source}", path.display())]
    CreateDir {
        /// The directory.
        path: PathBuf,
        /// The I/O failure.
        source: std::io::Error,
    },
    /// A bundle file cannot be written.
    #[error("cannot write `{}`: {source}", path.display())]
    Write {
        /// The file.
        path: PathBuf,
        /// The I/O failure.
        source: std::io::Error,
    },
}

/// The platform a bundle is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum BundleTarget {
    /// A Cloudflare Worker: `worker.mjs` + `wrangler.toml`.
    Cloudflare,
}

/// Where `needs(kv)` routes read on Cloudflare (ADR-0058).
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum EdgeStore {
    /// A Workers KV namespace bound as `EDGE_KV`.
    Kv,
    /// A SQLite-backed Durable Object per shard, bound as `EDGE_STORE`. The
    /// origin publishes into it through a signed `POST`.
    DurableObject,
}

/// Which Durable Object a request reads from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum EdgeShard {
    /// One object per tenant, named by the request's subdomain, as
    /// `tenancy.source = "subdomain"` reads it at the origin.
    Subdomain,
    /// One object, `default`, for the whole app.
    Single,
}

/// Where the generated Worker gets a request's `EdgeIdentity` (ADR-0005).
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum EdgeIdentitySource {
    /// The session record that the origin publishes into the request's
    /// shard of the Durable Object store, found by the session cookie.
    Session,
}

/// The session cookie name that `session.cookie_name` sets by default.
pub const DEFAULT_SESSION_COOKIE: &str = "autumn.sid";

/// Options for `autumn edge bundle`.
pub struct BundleOptions<'a> {
    pub target: BundleTarget,
    pub capsule: &'a str,
    pub origin: Option<&'a str>,
    pub out: &'a str,
    pub name: Option<&'a str>,
    pub response_headers: &'a [String],
    pub probe_path: &'a str,
    pub no_probe: bool,
    pub store: EdgeStore,
    /// Only with `EdgeStore::DurableObject`. `None` is `Subdomain`.
    pub shard: Option<EdgeShard>,
    /// The tenancy base domain for `EdgeShard::Subdomain`.
    pub base_domain: Option<&'a str>,
    /// Only with `EdgeStore::DurableObject`.
    pub identity: Option<EdgeIdentitySource>,
    /// The session cookie for `EdgeIdentitySource::Session`. `None` is
    /// [`DEFAULT_SESSION_COOKIE`].
    pub session_cookie: Option<&'a str>,
}

/// What a bundle wrote.
#[derive(Debug)]
pub struct BundleReport {
    pub out: PathBuf,
    pub written: Vec<&'static str>,
    /// `false` when the config file already existed and was kept.
    pub config_written: bool,
    pub config_file: &'static str,
    /// Whether the config binds the Durable Object store.
    pub config_has_store: bool,
    pub capsule_bytes: usize,
}

/// The path the Worker answers publishes on. Same as the JS host's
/// `EDGE_PUBLISH_PATH`.
pub const PUBLISH_PATH: &str = "/__autumn/edge/publish";

/// The capsule's file name inside a bundle.
const CAPSULE_FILE: &str = "edge-capsule.wasm";
/// The generated Cloudflare entry module.
const WORKER_FILE: &str = "worker.mjs";
/// The Cloudflare config, written once.
const WRANGLER_FILE: &str = "wrangler.toml";
/// The KV binding name the generated entry reads.
pub const KV_BINDING: &str = "EDGE_KV";
/// The Durable Object binding of `--store durable-object`.
pub const STORE_BINDING: &str = "EDGE_STORE";
/// The Durable Object class the generated entry exports.
pub const STORE_CLASS: &str = "AutumnEdgeStore";
/// The Worker secret that signs publishes.
pub const PUBLISH_SECRET: &str = "EDGE_PUBLISH_SECRET";
/// The `[vars]` entry naming the origin.
pub const ORIGIN_VAR: &str = "ORIGIN_URL";
/// The `compatibility_date` a new `wrangler.toml` gets. A fixed, past date:
/// a date newer than the deploying `wrangler` is refused, and the bundle only
/// uses `fetch`, `Request`/`Response` and `WebAssembly`, which every date has.
const COMPATIBILITY_DATE: &str = "2026-09-01";

/// Run `autumn edge bundle`. Exits 1 on an error.
pub fn run(options: &BundleOptions<'_>) {
    let project = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    match bundle(options, &project) {
        Ok(report) => print!("{}", report_text(options, &report)),
        Err(err) => {
            eprintln!("\u{2717} {err}");
            std::process::exit(1);
        }
    }
}

/// What `run` prints for a written bundle.
fn report_text(options: &BundleOptions<'_>, report: &BundleReport) -> String {
    use std::fmt::Write as _;

    let mut out = String::new();
    let target = match options.target {
        BundleTarget::Cloudflare => "cloudflare",
    };
    let _ = writeln!(
        out,
        "\u{1F342} Edge bundle ({target}) in {} — capsule {} KB",
        report.out.display(),
        report.capsule_bytes / 1024
    );
    for file in &report.written {
        let _ = writeln!(out, "  wrote {file}");
    }
    if report.config_written {
        let _ = writeln!(
            out,
            "  wrote {} (yours to edit; later bundles keep it)",
            report.config_file
        );
    } else {
        let _ = writeln!(
            out,
            "  kept {} (delete it to have it generated again)",
            report.config_file
        );
        if options.origin.is_some() {
            let _ = writeln!(
                out,
                "  note: --origin was not applied; set {ORIGIN_VAR} in the kept {} instead",
                report.config_file
            );
        }
    }
    match options.store {
        EdgeStore::Kv => {
            let _ = writeln!(
                out,
                "\nDeploy it:\n  cd {} && npx wrangler deploy\n\
                 Bind a KV namespace as {KV_BINDING} in {WRANGLER_FILE} to give `needs(kv)` \
                 routes their store.",
                report.out.display()
            );
        }
        EdgeStore::DurableObject => {
            let _ = writeln!(
                out,
                "\nDeploy it:\n  cd {} && npx wrangler secret put {PUBLISH_SECRET} && npx \
                 wrangler deploy\n\
                 The origin publishes with the same secret to https://<worker host>{}.",
                report.out.display(),
                PUBLISH_PATH
            );
            if !report.config_written && !report.config_has_store {
                let _ = writeln!(
                    out,
                    "  note: the kept {} has no {STORE_BINDING} binding; delete it to have it \
                     generated again, or add the binding and the migration by hand",
                    report.config_file
                );
            }
        }
    }
    out
}

/// Write the bundle under `project`. `Err` is a message for the author.
///
/// # Errors
///
/// An unreadable or invalid capsule, a capsule that imports something the JS
/// host does not provide, a bad `--origin` or `--response-header`, a missing
/// `--origin` for a new config, or an I/O failure.
pub fn bundle(options: &BundleOptions<'_>, project: &Path) -> Result<BundleReport, BundleError> {
    let capsule_path = project.join(options.capsule);
    let wasm = std::fs::read(&capsule_path).map_err(|source| BundleError::ReadCapsule {
        capsule: options.capsule.to_owned(),
        source,
    })?;
    let artifact = EdgeArtifact::from_bytes(&wasm).map_err(|err| BundleError::NotCapsule {
        capsule: options.capsule.to_owned(),
        reason: err.to_string(),
    })?;
    let imports = artifact.imports();
    let missing = js::unprovided_imports(imports.iter().map(String::as_str));
    if !missing.is_empty() {
        return Err(BundleError::UnprovidedImports {
            capsule: options.capsule.to_owned(),
            missing: missing.iter().map(ToString::to_string).collect(),
        });
    }

    let origin = options.origin.map(origin_base).transpose()?;
    let headers = response_headers(options.response_headers)?;
    if !options.probe_path.starts_with('/') {
        return Err(BundleError::ProbePath {
            path: options.probe_path.to_owned(),
        });
    }

    let store = store_options(options)?;

    let out = project.join(options.out);
    std::fs::create_dir_all(&out).map_err(|source| BundleError::CreateDir {
        path: out.clone(),
        source,
    })?;
    let write = |file: &str, bytes: &[u8]| {
        std::fs::write(out.join(file), bytes).map_err(|source| BundleError::Write {
            path: out.join(file),
            source,
        })
    };

    match options.target {
        BundleTarget::Cloudflare => {
            let config_path = out.join(WRANGLER_FILE);
            let config_written = !config_path.exists();
            if config_written {
                let origin = origin
                    .as_deref()
                    .ok_or_else(|| BundleError::MissingOrigin {
                        config: config_path.clone(),
                    })?;
                let name = match options.name {
                    Some(name) => worker_name(name)?,
                    None => default_worker_name(project),
                };
                write(
                    WRANGLER_FILE,
                    wrangler_toml(&name, origin, options.store).as_bytes(),
                )?;
            }
            let config_has_store = std::fs::read_to_string(&config_path)
                .is_ok_and(|config| config.contains(&format!("\"{STORE_BINDING}\"")));
            write(CAPSULE_FILE, &wasm)?;
            write(js::HOST_FILE_NAME, js::HOST.as_bytes())?;
            write(
                WORKER_FILE,
                worker_module(
                    &headers,
                    !options.no_probe,
                    options.probe_path,
                    store.as_ref(),
                )
                .as_bytes(),
            )?;
            write(".gitignore", GITIGNORE.as_bytes())?;
            Ok(BundleReport {
                out,
                written: vec![CAPSULE_FILE, js::HOST_FILE_NAME, WORKER_FILE, ".gitignore"],
                config_written,
                config_file: WRANGLER_FILE,
                config_has_store,
                capsule_bytes: wasm.len(),
            })
        }
    }
}

/// Parse each `--response-header` into a name and a visible-ASCII value.
fn response_headers(raw_headers: &[String]) -> Result<Vec<(String, String)>, BundleError> {
    raw_headers
        .iter()
        .map(|raw| {
            let (name, value) = crate::edge::parse_response_header(raw)
                .map_err(|err| BundleError::ResponseHeader { reason: err })?;
            let value = value
                .to_str()
                .map_err(|_| BundleError::HeaderNotAscii { raw: raw.clone() })?
                .to_owned();
            Ok((name.as_str().to_owned(), value))
        })
        .collect()
}

/// The Durable Object store flags, checked. `None` for Workers KV.
struct StoreWorker {
    shard: EdgeShard,
    /// The tenancy base domain for `EdgeShard::Subdomain`.
    base_domain: Option<String>,
    /// The session cookie when the Worker reads identity from the store.
    session_cookie: Option<String>,
}

fn store_options(options: &BundleOptions<'_>) -> Result<Option<StoreWorker>, BundleError> {
    let shard = match (options.store, options.shard) {
        (EdgeStore::Kv, Some(_)) => {
            return Err(BundleError::ShardNeedsStore);
        }
        (EdgeStore::Kv, None) => None,
        (EdgeStore::DurableObject, shard) => Some(shard.unwrap_or(EdgeShard::Subdomain)),
    };
    let base_domain = match (shard, options.base_domain) {
        (Some(EdgeShard::Subdomain), Some(raw)) => Some(base_domain(raw)?),
        (_, Some(_)) => return Err(BundleError::BaseDomainNeedsShard),
        (_, None) => None,
    };
    let session_cookie = match (shard, options.identity, options.session_cookie) {
        (None, Some(_), _) => return Err(BundleError::IdentityNeedsStore),
        (_, None, Some(_)) => return Err(BundleError::SessionCookieNeedsIdentity),
        (_, None, None) => None,
        (Some(_), Some(EdgeIdentitySource::Session), raw) => {
            Some(cookie_name(raw.unwrap_or(DEFAULT_SESSION_COOKIE))?)
        }
    };
    Ok(shard.map(|shard| StoreWorker {
        shard,
        base_domain,
        session_cookie,
    }))
}

/// A cookie name: letters, digits, `.`, `_` and `-`, at most 64.
fn cookie_name(raw: &str) -> Result<String, BundleError> {
    let valid = !raw.is_empty()
        && raw.len() <= 64
        && raw
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if valid {
        Ok(raw.to_owned())
    } else {
        Err(BundleError::SessionCookie {
            raw: raw.to_owned(),
        })
    }
}

/// The build outputs are regenerated; only the config is the author's.
const GITIGNORE: &str = "\
# Written by `autumn edge bundle`: regenerated on every bundle.
edge-capsule.wasm
autumn-edge-host.mjs
worker.mjs
.wrangler/
";

/// `https://origin.example.com` with no trailing `/`. `Err` names the rule.
fn origin_base(raw: &str) -> Result<String, BundleError> {
    let (scheme, rest) = raw
        .strip_prefix("https://")
        .map(|rest| ("https://", rest))
        .or_else(|| raw.strip_prefix("http://").map(|rest| ("http://", rest)))
        .ok_or_else(|| BundleError::OriginScheme {
            raw: raw.to_owned(),
        })?;
    let rest = rest.trim_end_matches('/');
    if rest.is_empty() || rest.starts_with('/') || rest.contains(['?', '#', ' ', '"', '\\']) {
        return Err(BundleError::OriginNotBase {
            raw: raw.to_owned(),
        });
    }
    Ok(format!("{scheme}{rest}"))
}

/// A DNS name for `--base-domain`, lowercased, with no leading or trailing
/// `.`. `Err` names the rule.
fn base_domain(raw: &str) -> Result<String, BundleError> {
    let name = raw.trim().trim_matches('.').to_ascii_lowercase();
    let valid = name.contains('.')
        && name.len() <= 253
        && name.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
                && !label.starts_with('-')
                && !label.ends_with('-')
        });
    if valid {
        Ok(name)
    } else {
        Err(BundleError::BaseDomain {
            raw: raw.to_owned(),
        })
    }
}

/// A Worker name: lowercase letters, digits and `-`, at most 63, starting and
/// ending with a letter or digit.
fn worker_name(raw: &str) -> Result<String, BundleError> {
    let valid = !raw.is_empty()
        && raw.len() <= 63
        && raw
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !raw.starts_with('-')
        && !raw.ends_with('-');
    if valid {
        Ok(raw.to_owned())
    } else {
        Err(BundleError::WorkerName {
            raw: raw.to_owned(),
        })
    }
}

/// `<package>-edge` from `Cargo.toml`, made into a Worker name.
fn default_worker_name(project: &Path) -> String {
    let package = std::fs::read_to_string(project.join("Cargo.toml"))
        .ok()
        .and_then(|manifest| manifest.parse::<toml::Table>().ok())
        .and_then(|table| {
            table
                .get("package")?
                .get("name")?
                .as_str()
                .map(str::to_owned)
        })
        .unwrap_or_else(|| "autumn".to_owned());
    let mut name: String = package
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    name = name.trim_matches('-').to_owned();
    name.truncate(58);
    let name = name.trim_end_matches('-');
    if name.is_empty() {
        "autumn-edge".to_owned()
    } else {
        format!("{name}-edge")
    }
}

fn toml_string(value: &str) -> String {
    toml::Value::String(value.to_owned()).to_string()
}

fn wrangler_toml(name: &str, origin: &str, store: EdgeStore) -> String {
    let head = format!(
        "# Written once by `autumn edge bundle --target cloudflare`; yours to edit.\n\
         # Later bundles rewrite the capsule, the host and worker.mjs, never this file.\n\
         name = {name}\n\
         main = \"{WORKER_FILE}\"\n\
         compatibility_date = \"{COMPATIBILITY_DATE}\"\n\
         \n\
         [vars]\n\
         # Every request the capsule declines is forwarded here, unchanged.\n\
         {ORIGIN_VAR} = {origin}\n\
         \n",
        name = toml_string(name),
        origin = toml_string(origin),
    );
    let store = match store {
        EdgeStore::Kv => format!(
            "# The `kv` capability. Without a binding, a `needs(kv)` route falls\n\
             # through to the origin. Create one with\n\
             #   npx wrangler kv namespace create {KV_BINDING}\n\
             # and put its id here. The origin publishes into it; the capsule reads.\n\
             # [[kv_namespaces]]\n\
             # binding = \"{KV_BINDING}\"\n\
             # id = \"<namespace id>\"\n"
        ),
        EdgeStore::DurableObject => format!(
            "# The `kv` capability: one SQLite-backed Durable Object per shard\n\
             # (ADR-0058). The origin publishes into it with a signed POST to\n\
             # {PUBLISH_PATH}; the capsule reads. Set the signing secret with\n\
             #   npx wrangler secret put {PUBLISH_SECRET}\n\
             # Without it, the Worker refuses every publish.\n\
             [[durable_objects.bindings]]\n\
             name = \"{STORE_BINDING}\"\n\
             class_name = \"{STORE_CLASS}\"\n\
             \n\
             [[migrations]]\n\
             tag = \"autumn-edge-store-v1\"\n\
             new_sqlite_classes = [\"{STORE_CLASS}\"]\n"
        ),
    };
    head + &store
}

/// The generated entry. `store` is `None` for Workers KV, else the shard
/// rule and the tenancy base domain of the Durable Object store.
fn worker_module(
    headers: &[(String, String)],
    probe: bool,
    probe_path: &str,
    store: Option<&StoreWorker>,
) -> String {
    let headers = serde_json::to_string(
        &headers
            .iter()
            .map(|(name, value)| [name.as_str(), value.as_str()])
            .collect::<Vec<_>>(),
    )
    .unwrap_or_else(|_| "[]".to_owned());
    let probe_path = serde_json::to_string(probe_path).unwrap_or_else(|_| "\"/\"".to_owned());
    store.map_or_else(
        || kv_worker_module(&headers, probe, &probe_path),
        |store| store_worker_module(&headers, probe, &probe_path, store),
    )
}

/// The entry for Workers KV. `headers` and `probe_path` are JS literals.
fn kv_worker_module(headers: &str, probe: bool, probe_path: &str) -> String {
    let host = js::HOST_FILE_NAME;
    format!(
        r#"// Written by `autumn edge bundle --target cloudflare` (ADR-0024). Every
// bundle rewrites this file: configure the Worker in wrangler.toml.
//
// The capsule serves the GET/HEAD requests it can; every other request goes
// to the origin unchanged. See docs/guide/edge.md.
import capsule from "./{CAPSULE_FILE}";
import {{ createEdgeGateway }} from "./{host}";

// `--response-header` values, set on every edge response.
const RESPONSE_HEADERS = {headers};

let gateway = null;

export default {{
  async fetch(request, env) {{
    if (!env.{ORIGIN_VAR}) {{
      return new Response("{ORIGIN_VAR} is not set in wrangler.toml\n", {{ status: 500 }});
    }}
    gateway ??= createEdgeGateway({{
      capsule,
      origin: env.{ORIGIN_VAR},
      kv: env.{KV_BINDING} ?? null,
      responseHeaders: RESPONSE_HEADERS,
      probeOrigin: {probe},
      probePath: {probe_path},
      clientIp: (r) => r.headers.get("cf-connecting-ip"),
    }});
    return gateway.fetch(request);
  }},
}};
"#
    )
}

/// The entry for the Durable Object store. `headers` and `probe_path` are
/// JS literals.
fn store_worker_module(
    headers: &str,
    probe: bool,
    probe_path: &str,
    store: &StoreWorker,
) -> String {
    let host = js::HOST_FILE_NAME;
    let identity = store.session_cookie.as_deref().map_or_else(String::new, |cookie| {
        let cookie = serde_json::to_string(cookie).unwrap_or_else(|_| "null".to_owned());
        format!(
            "      // The session record the origin publishes for the session cookie.\n      \
             identity: sessionIdentity({{\n        cookieName: {cookie},\n        \
             sessionsFor: (r) => {{\n          const shard = shardOf(r);\n          \
             return shard && env.{STORE_BINDING} ? durableObjectSessions(env.{STORE_BINDING}, shard) : null;\n        \
             }},\n      }}),\n"
        )
    });
    let shard = match store.shard {
        EdgeShard::Subdomain => {
            let base =
                serde_json::to_string(&store.base_domain).unwrap_or_else(|_| "null".to_owned());
            format!(
                "// The tenant of a request, as `tenancy.source = \"subdomain\"` reads it.\n\
                 const BASE_DOMAIN = {base};\n\
                 const shardOf = (request) => subdomainShard(new URL(request.url).hostname, BASE_DOMAIN);\n"
            )
        }
        EdgeShard::Single => {
            "// One store for the whole app.\nconst shardOf = () => \"default\";\n".to_owned()
        }
    };
    format!(
        r#"// Written by `autumn edge bundle --target cloudflare --store durable-object`
// (ADR-0024, ADR-0058). Every bundle rewrites this file: configure the
// Worker in wrangler.toml.
//
// The capsule serves the GET/HEAD requests it can; every other request goes
// to the origin unchanged. `needs(kv)` reads come from the request's shard
// of the Durable Object store; the origin publishes into it. See
// docs/guide/edge.md.
import {{ DurableObject }} from "cloudflare:workers";
import capsule from "./{CAPSULE_FILE}";
import {{
  EDGE_PUBLISH_PATH,
  EdgeStore,
  createEdgeGateway,
  durableObjectKv,
  durableObjectSessions,
  handlePublish,
  sessionIdentity,
  subdomainShard,
}} from "./{host}";

// `--response-header` values, set on every edge response.
const RESPONSE_HEADERS = {headers};

{shard}
/// One shard's store. The Worker calls `read` and `publish` over RPC.
export class {STORE_CLASS} extends DurableObject {{
  constructor(ctx, env) {{
    super(ctx, env);
    this.store = new EdgeStore(ctx.storage);
  }}

  read(key) {{
    return this.store.read(key);
  }}

  publish(batch) {{
    return this.store.publish(batch);
  }}
}}

let gateway = null;

export default {{
  async fetch(request, env) {{
    if (new URL(request.url).pathname === EDGE_PUBLISH_PATH) {{
      return handlePublish(request, {{
        secret: env.{PUBLISH_SECRET},
        namespace: env.{STORE_BINDING},
      }});
    }}
    if (!env.{ORIGIN_VAR}) {{
      return new Response("{ORIGIN_VAR} is not set in wrangler.toml\n", {{ status: 500 }});
    }}
    gateway ??= createEdgeGateway({{
      capsule,
      origin: env.{ORIGIN_VAR},
      kvFor: (r) => {{
        const shard = shardOf(r);
        return shard && env.{STORE_BINDING} ? durableObjectKv(env.{STORE_BINDING}, shard) : null;
      }},
{identity}      responseHeaders: RESPONSE_HEADERS,
      probeOrigin: {probe},
      probePath: {probe_path},
      clientIp: (r) => r.headers.get("cf-connecting-ip"),
    }});
    return gateway.fetch(request);
  }},
}};
"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const OK_CAPSULE: &str = r#"(module
  (import "wasi_snapshot_preview1" "fd_write" (func (param i32 i32 i32 i32) (result i32)))
  (memory (export "memory") 1)
  (func (export "_start")))"#;

    fn project(wat: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("Cargo.toml"),
            "[package]\nname = \"My_App\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("capsule.wasm"),
            wat::parse_str(wat).unwrap(),
        )
        .unwrap();
        dir
    }

    fn options<'a>(origin: Option<&'a str>, headers: &'a [String]) -> BundleOptions<'a> {
        BundleOptions {
            target: BundleTarget::Cloudflare,
            capsule: "capsule.wasm",
            origin,
            out: "edge/cloudflare",
            name: None,
            response_headers: headers,
            probe_path: "/",
            no_probe: false,
            store: EdgeStore::Kv,
            shard: None,
            base_domain: None,
            identity: None,
            session_cookie: None,
        }
    }

    fn durable(origin: Option<&str>) -> BundleOptions<'_> {
        BundleOptions {
            store: EdgeStore::DurableObject,
            ..options(origin, &[])
        }
    }

    #[test]
    fn a_bundle_holds_the_capsule_the_host_the_entry_and_a_config() {
        let dir = project(OK_CAPSULE);
        let headers = ["access-control-allow-origin: *".to_owned()];
        let report = bundle(
            &options(Some("https://origin.example.com/"), &headers),
            dir.path(),
        )
        .unwrap();
        assert!(report.config_written);
        let out = dir.path().join("edge/cloudflare");
        assert_eq!(
            std::fs::read(out.join("edge-capsule.wasm")).unwrap(),
            std::fs::read(dir.path().join("capsule.wasm")).unwrap()
        );
        assert_eq!(
            std::fs::read_to_string(out.join("autumn-edge-host.mjs")).unwrap(),
            js::HOST
        );
        let worker = std::fs::read_to_string(out.join("worker.mjs")).unwrap();
        assert!(worker.contains(r#"import capsule from "./edge-capsule.wasm";"#));
        assert!(
            worker.contains(r#"const RESPONSE_HEADERS = [["access-control-allow-origin","*"]];"#)
        );
        assert!(worker.contains("probeOrigin: true"));
        let config: toml::Table = std::fs::read_to_string(out.join("wrangler.toml"))
            .unwrap()
            .parse()
            .unwrap();
        assert_eq!(config["name"].as_str(), Some("my-app-edge"));
        assert_eq!(config["main"].as_str(), Some("worker.mjs"));
        assert_eq!(
            config["vars"]["ORIGIN_URL"].as_str(),
            Some("https://origin.example.com")
        );
        let ignore = std::fs::read_to_string(out.join(".gitignore")).unwrap();
        assert!(!ignore.contains("wrangler.toml"));
    }

    #[test]
    fn a_later_bundle_keeps_the_config_and_rewrites_the_outputs() {
        let dir = project(OK_CAPSULE);
        bundle(&options(Some("https://a.example"), &[]), dir.path()).unwrap();
        let out = dir.path().join("edge/cloudflare");
        std::fs::write(out.join("wrangler.toml"), "# mine\n").unwrap();
        std::fs::write(out.join("worker.mjs"), "stale").unwrap();
        // No --origin needed once the config exists.
        let report = bundle(&options(None, &[]), dir.path()).unwrap();
        assert!(!report.config_written);
        assert_eq!(
            std::fs::read_to_string(out.join("wrangler.toml")).unwrap(),
            "# mine\n"
        );
        assert_ne!(
            std::fs::read_to_string(out.join("worker.mjs")).unwrap(),
            "stale"
        );
    }

    #[test]
    fn a_new_bundle_needs_an_origin() {
        let dir = project(OK_CAPSULE);
        let err = bundle(&options(None, &[]), dir.path())
            .unwrap_err()
            .to_string();
        assert!(err.contains("--origin is required"), "{err}");
    }

    #[test]
    fn a_capsule_the_host_cannot_link_is_refused_by_name() {
        let dir = project(
            r#"(module
  (import "wasi_snapshot_preview1" "path_open" (func (param i32 i32 i32 i32 i32 i64 i64 i32 i32) (result i32)))
  (memory (export "memory") 1)
  (func (export "_start")))"#,
        );
        let err = bundle(&options(Some("https://o.example"), &[]), dir.path())
            .unwrap_err()
            .to_string();
        assert!(err.contains("wasi_snapshot_preview1::path_open"), "{err}");
        assert!(!dir.path().join("edge/cloudflare").exists());
    }

    #[test]
    fn bad_inputs_are_named() {
        let dir = project(OK_CAPSULE);
        for (origin, expected) in [
            ("origin.example.com", "must start with http"),
            ("https://", "must be a base URL"),
            ("https://o.example/?x=1", "must be a base URL"),
        ] {
            let err = bundle(&options(Some(origin), &[]), dir.path())
                .unwrap_err()
                .to_string();
            assert!(err.contains(expected), "{origin}: {err}");
        }
        let headers = ["set-cookie: a=b".to_owned()];
        let err = bundle(&options(Some("https://o.example"), &headers), dir.path())
            .unwrap_err()
            .to_string();
        assert!(err.contains("set-cookie"), "{err}");
        let mut named = options(Some("https://o.example"), &[]);
        named.name = Some("Bad_Name");
        assert!(
            bundle(&named, dir.path())
                .unwrap_err()
                .to_string()
                .contains("Worker name")
        );
        let mut missing = options(Some("https://o.example"), &[]);
        missing.capsule = "nope.wasm";
        assert!(
            bundle(&missing, dir.path())
                .unwrap_err()
                .to_string()
                .contains("autumn build")
        );
    }

    #[test]
    fn worker_names_are_sanitized() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(default_worker_name(dir.path()), "autumn-edge");
        std::fs::write(
            dir.path().join("Cargo.toml"),
            "[package]\nname = \"__Edge.Greeting__\"\n",
        )
        .unwrap();
        assert_eq!(default_worker_name(dir.path()), "edge-greeting-edge");
        assert!(worker_name("ok-name-1").is_ok());
        for bad in ["", "-x", "x-", "A", &"a".repeat(64)] {
            assert!(worker_name(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_report_names_what_was_written_and_how_to_deploy() {
        let dir = project(OK_CAPSULE);
        let first = options(Some("https://o.example"), &[]);
        let report = bundle(&first, dir.path()).unwrap();
        let text = report_text(&first, &report);
        assert!(text.contains("Edge bundle (cloudflare)"), "{text}");
        for file in [
            "edge-capsule.wasm",
            "autumn-edge-host.mjs",
            "worker.mjs",
            ".gitignore",
        ] {
            assert!(text.contains(&format!("  wrote {file}")), "{file}: {text}");
        }
        assert!(
            text.contains("wrote wrangler.toml (yours to edit"),
            "{text}"
        );
        assert!(text.contains("npx wrangler deploy"), "{text}");
        assert!(!text.contains("note: --origin"), "{text}");

        // Bundling again with --origin keeps the config and says the flag
        // did not apply.
        let again = bundle(&first, dir.path()).unwrap();
        let text = report_text(&first, &again);
        assert!(text.contains("kept wrangler.toml"), "{text}");
        assert!(
            text.contains("note: --origin was not applied; set ORIGIN_URL"),
            "{text}"
        );
        let quiet = options(None, &[]);
        assert!(!report_text(&quiet, &again).contains("note: --origin"));
    }

    #[test]
    fn no_probe_turns_the_probe_off() {
        let worker = worker_module(&[], false, "/health", None);
        assert!(worker.contains("probeOrigin: false"));
        assert!(worker.contains(r#"probePath: "/health""#));
        assert!(worker.contains("const RESPONSE_HEADERS = [];"));
    }

    #[test]
    fn a_durable_object_bundle_binds_the_store_and_answers_publishes() {
        let dir = project(OK_CAPSULE);
        let mut opts = durable(Some("https://o.example"));
        opts.base_domain = Some("Example.COM.");
        let report = bundle(&opts, dir.path()).unwrap();
        assert!(report.config_has_store);
        let out = dir.path().join("edge/cloudflare");
        let config: toml::Table = std::fs::read_to_string(out.join("wrangler.toml"))
            .unwrap()
            .parse()
            .unwrap();
        let binding = &config["durable_objects"]["bindings"][0];
        assert_eq!(binding["name"].as_str(), Some(STORE_BINDING));
        assert_eq!(binding["class_name"].as_str(), Some(STORE_CLASS));
        let migration = &config["migrations"][0];
        assert_eq!(
            migration["new_sqlite_classes"][0].as_str(),
            Some(STORE_CLASS)
        );
        assert!(config.get("kv_namespaces").is_none());

        let worker = std::fs::read_to_string(out.join("worker.mjs")).unwrap();
        assert!(worker.contains(r#"import { DurableObject } from "cloudflare:workers";"#));
        assert!(worker.contains("export class AutumnEdgeStore extends DurableObject"));
        assert!(worker.contains("secret: env.EDGE_PUBLISH_SECRET"));
        assert!(worker.contains(r#"const BASE_DOMAIN = "example.com";"#));
        assert!(worker.contains("durableObjectKv(env.EDGE_STORE, shard)"));
        assert!(!worker.contains("env.EDGE_KV"));
        // Every name the entry imports is one the host exports.
        for name in [
            "EDGE_PUBLISH_PATH",
            "EdgeStore",
            "createEdgeGateway",
            "durableObjectKv",
            "handlePublish",
            "subdomainShard",
        ] {
            assert!(
                js::HOST.contains(&format!("export const {name} "))
                    || js::HOST.contains(&format!("export class {name} "))
                    || js::HOST.contains(&format!("export function {name}("))
                    || js::HOST.contains(&format!("export async function {name}(")),
                "the host does not export `{name}`"
            );
        }
        assert!(js::HOST.contains(&format!(
            "export const EDGE_PUBLISH_PATH = \"{PUBLISH_PATH}\";"
        )));

        let text = report_text(&opts, &report);
        assert!(
            text.contains("wrangler secret put EDGE_PUBLISH_SECRET"),
            "{text}"
        );
        assert!(text.contains(PUBLISH_PATH), "{text}");
    }

    #[test]
    fn the_shard_rule_is_written_into_the_entry() {
        let worker = |shard| StoreWorker {
            shard,
            base_domain: None,
            session_cookie: None,
        };
        let subdomain = worker_module(&[], true, "/", Some(&worker(EdgeShard::Subdomain)));
        assert!(subdomain.contains("const BASE_DOMAIN = null;"));
        assert!(subdomain.contains("subdomainShard(new URL(request.url).hostname, BASE_DOMAIN)"));
        let single = worker_module(&[], true, "/", Some(&worker(EdgeShard::Single)));
        assert!(single.contains(r#"const shardOf = () => "default";"#));
        assert!(!single.contains("BASE_DOMAIN"));
        assert!(!single.contains("identity:"), "no identity unless asked");
    }

    #[test]
    fn identity_session_reads_the_session_record_for_the_cookie() {
        let dir = project(OK_CAPSULE);
        let mut opts = durable(Some("https://o.example"));
        opts.identity = Some(EdgeIdentitySource::Session);
        bundle(&opts, dir.path()).unwrap();
        let worker =
            std::fs::read_to_string(dir.path().join("edge/cloudflare/worker.mjs")).unwrap();
        assert!(worker.contains(r#"cookieName: "autumn.sid","#), "{worker}");
        assert!(
            worker.contains("durableObjectSessions(env.EDGE_STORE, shard)"),
            "{worker}"
        );

        opts.session_cookie = Some("app_sid");
        bundle(&opts, dir.path()).unwrap();
        let worker =
            std::fs::read_to_string(dir.path().join("edge/cloudflare/worker.mjs")).unwrap();
        assert!(worker.contains(r#"cookieName: "app_sid","#), "{worker}");
    }

    #[test]
    fn identity_flags_are_checked() {
        let dir = project(OK_CAPSULE);
        let mut kv_identity = options(Some("https://o.example"), &[]);
        kv_identity.identity = Some(EdgeIdentitySource::Session);
        assert!(
            bundle(&kv_identity, dir.path())
                .unwrap_err()
                .to_string()
                .contains("--identity needs --store durable-object")
        );
        let mut cookie_only = durable(Some("https://o.example"));
        cookie_only.session_cookie = Some("sid");
        assert!(
            bundle(&cookie_only, dir.path())
                .unwrap_err()
                .to_string()
                .contains("--session-cookie needs --identity session")
        );
        for bad in ["", "a b", "a;b", "a=b", "\"q\""] {
            let mut opts = durable(Some("https://o.example"));
            opts.identity = Some(EdgeIdentitySource::Session);
            opts.session_cookie = Some(bad);
            assert!(
                bundle(&opts, dir.path())
                    .unwrap_err()
                    .to_string()
                    .contains("is not a cookie name"),
                "{bad}"
            );
        }
    }

    #[test]
    fn a_kept_config_without_the_store_is_named() {
        let dir = project(OK_CAPSULE);
        bundle(&options(Some("https://o.example"), &[]), dir.path()).unwrap();
        let opts = durable(None);
        let report = bundle(&opts, dir.path()).unwrap();
        assert!(!report.config_written && !report.config_has_store);
        let text = report_text(&opts, &report);
        assert!(text.contains("has no EDGE_STORE binding"), "{text}");
    }

    #[test]
    fn store_flags_are_checked() {
        let dir = project(OK_CAPSULE);
        let mut kv_shard = options(Some("https://o.example"), &[]);
        kv_shard.shard = Some(EdgeShard::Single);
        assert!(
            bundle(&kv_shard, dir.path())
                .unwrap_err()
                .to_string()
                .contains("--shard needs --store durable-object")
        );
        let mut single_base = durable(Some("https://o.example"));
        single_base.shard = Some(EdgeShard::Single);
        single_base.base_domain = Some("example.com");
        assert!(
            bundle(&single_base, dir.path())
                .unwrap_err()
                .to_string()
                .contains("--base-domain needs --shard subdomain")
        );
        for bad in ["localhost", "", "a..b", "-a.com", "a_b.com", "ex ample.com"] {
            let mut opts = durable(Some("https://o.example"));
            opts.base_domain = Some(bad);
            assert!(
                bundle(&opts, dir.path())
                    .unwrap_err()
                    .to_string()
                    .contains("is not a domain name"),
                "{bad}"
            );
        }
        assert!(!dir.path().join("edge/cloudflare").exists());
    }
}
