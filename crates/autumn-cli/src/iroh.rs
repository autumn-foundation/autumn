//! `autumn iroh`: reach an app over iroh from this machine.
//!
//! The CLI has its own iroh identity: a secret key file in the user's
//! config directory. `autumn iroh id` prints its endpoint id. Put that id in
//! the app's `[iroh] allowed_peers`.
//!
//! `autumn iroh forward` opens a local HTTP port that sends each request to
//! the app over iroh. `autumn monitor` and `autumn export` accept an
//! `iroh://` URL and do the same for one run.
//!
//! The network part needs the CLI's `iroh` feature. The parsing and the
//! checks in this file compile in every build.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use autumn_web::config::{IrohAddressLookup, IrohConfig, IrohRelayMode};

/// The default local address of `autumn iroh forward`.
pub const DEFAULT_LISTEN: &str = "127.0.0.1:7070";

/// The default time limit for one forwarded request, in seconds.
pub const DEFAULT_TIMEOUT_SECS: u64 = 60;

/// The env variable for `--iroh-key`.
const KEY_ENV: &str = "AUTUMN_CLI_IROH_KEY";

/// The env variable for `--iroh-relay`.
const RELAY_ENV: &str = "AUTUMN_CLI_IROH_RELAY";

/// The message for a build without the `iroh` feature.
#[cfg_attr(
    feature = "iroh",
    allow(dead_code, reason = "used without the feature")
)]
const NO_FEATURE: &str = "this autumn was built without the `iroh` feature; install it with \
                          `cargo install autumn-cli --features iroh`";

/// The iroh settings of the CLI's own endpoint.
#[derive(Debug, Clone, Default, PartialEq, Eq, clap::Args)]
pub struct IrohArgs {
    /// The CLI's iroh secret key file. Created with mode 0600 on first use.
    /// Default: `<config dir>/autumn/iroh/cli.key`.
    #[arg(long = "iroh-key", env = KEY_ENV, value_name = "PATH")]
    pub key: Option<PathBuf>,

    /// The relays: `disabled` (default), `n0`, or relay URLs,
    /// comma-separated. To reach a node behind NAT, set a relay.
    #[arg(
        long = "iroh-relay",
        env = RELAY_ENV,
        value_delimiter = ',',
        value_name = "RELAY"
    )]
    pub relay: Vec<String>,

    /// Accept `http://` relay URLs, for a local or test relay.
    #[arg(long = "iroh-allow-http-relay")]
    pub allow_http_relay: bool,

    /// Publish the CLI's addresses to the DNS of n0, and find peers there.
    /// Then `iroh://<endpoint-id>` is enough to dial.
    #[arg(long = "iroh-n0-dns")]
    pub n0_dns: bool,
}

/// `autumn iroh` subcommands.
#[derive(Debug, Clone, PartialEq, Eq, clap::Subcommand)]
pub enum IrohCommands {
    /// Print the endpoint id of this machine's CLI.
    ///
    /// Add it to the app's `[iroh] allowed_peers`. The secret key file is
    /// created on first use and never printed.
    Id {
        #[command(flatten)]
        iroh: IrohArgs,
    },
    /// Forward a local HTTP port to an app on iroh.
    ///
    /// Each request to the local port goes to the app as HTTP/3 over iroh.
    /// The app sees this machine's endpoint id as the caller. Use it for
    /// `/actuator`, MCP, `curl` or a browser.
    ///
    /// Examples:
    ///   autumn iroh forward iroh://<endpoint-id>@203.0.113.7:7947
    ///   autumn iroh forward <endpoint-id> --iroh-relay n0 --iroh-n0-dns
    #[command(verbatim_doc_comment)]
    Forward {
        /// The app: `<endpoint-id>`, `<endpoint-id>@<ip:port>`, or
        /// `iroh://` with one of these.
        peer: String,

        /// The local address to listen on.
        #[arg(long, default_value = DEFAULT_LISTEN)]
        listen: SocketAddr,

        /// Listen on an address that is not loopback. Every host that can
        /// reach it then calls the app as this machine's endpoint id.
        #[arg(long)]
        allow_non_loopback: bool,

        /// The time limit for one request, in seconds.
        #[arg(
            long,
            default_value_t = DEFAULT_TIMEOUT_SECS,
            value_parser = clap::value_parser!(u64).range(1..)
        )]
        timeout_secs: u64,

        #[command(flatten)]
        iroh: IrohArgs,
    },
}

/// Whether `url` is an `iroh://` URL.
#[must_use]
pub fn is_iroh_url(url: &str) -> bool {
    url.len() > 7
        && url
            .get(..7)
            .is_some_and(|scheme| scheme.eq_ignore_ascii_case("iroh://"))
}

/// The default key file: `<config dir>/autumn/iroh/cli.key`.
#[cfg_attr(
    not(feature = "iroh"),
    allow(dead_code, reason = "used with the feature")
)]
fn default_key_path(config_dir: &Path) -> PathBuf {
    config_dir.join("autumn").join("iroh").join("cli.key")
}

/// The key file: `--iroh-key`, else the default.
///
/// # Errors
///
/// Returns a message when no flag is given and the system has no config
/// directory.
#[cfg_attr(
    not(feature = "iroh"),
    allow(dead_code, reason = "used with the feature")
)]
pub fn key_path(args: &IrohArgs) -> Result<PathBuf, String> {
    if let Some(path) = &args.key {
        return Ok(path.clone());
    }
    directories::BaseDirs::new()
        .map(|dirs| default_key_path(dirs.config_dir()))
        .ok_or_else(|| "no config directory for the iroh key: pass --iroh-key <PATH>".to_owned())
}

/// The `[iroh]` config of the CLI's endpoint. It dials only: it serves no
/// app and keeps no allow-list.
///
/// # Errors
///
/// Returns a message when a relay setting is not valid.
#[cfg_attr(
    not(feature = "iroh"),
    allow(dead_code, reason = "used with the feature")
)]
pub fn node_config(
    args: &IrohArgs,
    key_path: PathBuf,
    bind_addr: &str,
) -> Result<IrohConfig, String> {
    let relays: Vec<&str> = args
        .relay
        .iter()
        .map(|relay| relay.trim())
        .filter(|relay| !relay.is_empty())
        .collect();
    let (relay, relay_urls) = match relays.as_slice() {
        [] | ["disabled"] => (IrohRelayMode::Disabled, Vec::new()),
        ["n0"] => (IrohRelayMode::N0, Vec::new()),
        urls if urls.iter().all(|url| !matches!(*url, "disabled" | "n0")) => (
            IrohRelayMode::Custom,
            urls.iter().map(|url| (*url).to_owned()).collect(),
        ),
        _ => {
            return Err(
                "--iroh-relay is `disabled`, `n0`, or one or more relay URLs; do not mix them"
                    .to_owned(),
            );
        }
    };
    let config = IrohConfig {
        enabled: true,
        secret_key_path: key_path,
        bind_addr: bind_addr.to_owned(),
        relay,
        relay_urls,
        address_lookup: if args.n0_dns {
            IrohAddressLookup::N0Dns
        } else {
            IrohAddressLookup::Static
        },
        allow_http_relay: args.allow_http_relay,
        ..IrohConfig::default()
    };
    config
        .validate()
        .map_err(|err| format!("--iroh-relay: {err}"))?;
    Ok(config)
}

/// The local UDP address for dialing `peer`: IPv6 for an IPv6 peer address,
/// else IPv4. One endpoint binds one address family.
#[cfg_attr(
    not(feature = "iroh"),
    allow(dead_code, reason = "used with the feature")
)]
fn bind_addr_for(peer: &str) -> &'static str {
    let ipv6 = peer
        .rsplit_once('@')
        .is_some_and(|(_, addr)| addr.starts_with('['));
    if ipv6 { "[::]:0" } else { "0.0.0.0:0" }
}

/// Check that the local listen address is loopback, unless allowed.
///
/// # Errors
///
/// Returns a message for an address that is not loopback without
/// `allow_non_loopback`.
#[cfg_attr(
    not(feature = "iroh"),
    allow(dead_code, reason = "used with the feature")
)]
pub fn check_listen(addr: SocketAddr, allow_non_loopback: bool) -> Result<(), String> {
    if addr.ip().is_loopback() || allow_non_loopback {
        return Ok(());
    }
    Err(format!(
        "{addr} is not a loopback address: every host that can reach it would call the app as \
         this machine's endpoint id. To listen there, pass --allow-non-loopback"
    ))
}

/// This machine's endpoint id. Creates the key file on first use.
///
/// # Errors
///
/// Returns a message when the key file cannot be read or created.
#[cfg(feature = "iroh")]
pub fn endpoint_id(args: &IrohArgs) -> Result<String, String> {
    let path = key_path(args)?;
    let key = autumn_web::iroh::load_or_create_secret_key(&path).map_err(|err| err.to_string())?;
    Ok(key.public().to_string())
}

/// Bind the CLI's endpoint, to dial `peer`.
#[cfg(feature = "iroh")]
async fn bind(args: &IrohArgs, peer: &str) -> Result<autumn_web::iroh::IrohNode, String> {
    let config = node_config(args, key_path(args)?, bind_addr_for(peer))?;
    autumn_web::iroh::IrohNode::bind(&config)
        .await
        .map_err(|err| err.to_string())
}

/// A runtime for the iroh endpoint.
#[cfg(feature = "iroh")]
fn runtime() -> Result<tokio::runtime::Runtime, String> {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .map_err(|err| format!("could not start the async runtime: {err}"))
}

/// Run an `autumn iroh` subcommand.
///
/// # Errors
///
/// Returns a message when the command fails.
#[cfg_attr(
    not(feature = "iroh"),
    allow(clippy::needless_pass_by_value, reason = "the iroh build consumes it")
)]
pub fn run(command: IrohCommands) -> Result<(), String> {
    #[cfg(not(feature = "iroh"))]
    {
        let _ = command;
        Err(NO_FEATURE.to_owned())
    }
    #[cfg(feature = "iroh")]
    match command {
        IrohCommands::Id { iroh } => {
            println!("{}", endpoint_id(&iroh)?);
            Ok(())
        }
        IrohCommands::Forward {
            peer,
            listen,
            allow_non_loopback,
            timeout_secs,
            iroh,
        } => {
            check_listen(listen, allow_non_loopback)?;
            runtime()?.block_on(forward(&peer, listen, timeout_secs, &iroh))
        }
    }
}

/// Serve `autumn iroh forward` until Ctrl-C.
#[cfg(feature = "iroh")]
async fn forward(
    peer: &str,
    listen: SocketAddr,
    timeout_secs: u64,
    args: &IrohArgs,
) -> Result<(), String> {
    let node = bind(args, peer).await?;
    let gateway = autumn_web::iroh::Gateway::new(node.clone(), peer)
        .map_err(|err| err.to_string())?
        .timeout(std::time::Duration::from_secs(timeout_secs));
    let listener = tokio::net::TcpListener::bind(listen)
        .await
        .map_err(|err| format!("could not listen on {listen}: {err}"))?;
    let local = listener
        .local_addr()
        .map_err(|err| format!("could not read the local address: {err}"))?;
    eprintln!(
        "Forwarding http://{local} to iroh peer {}, as endpoint {}",
        gateway.peer(),
        node.id()
    );
    eprintln!("Press Ctrl-C to stop.");
    let served = gateway
        .serve(listener, async {
            let _ = tokio::signal::ctrl_c().await;
            eprintln!("Stopping after the requests in progress. Press Ctrl-C again to stop now.");
            tokio::spawn(async {
                let _ = tokio::signal::ctrl_c().await;
                std::process::exit(130);
            });
        })
        .await;
    node.close().await;
    served.map_err(|err| format!("the gateway stopped: {err}"))
}

/// The URL for an HTTP client to use: `url` as it is, or, for an `iroh://`
/// URL, the URL of a local gateway to it. The gateway runs on a background
/// thread until the process ends.
///
/// # Errors
///
/// Returns a message when the gateway cannot start.
pub fn local_url(url: &str, args: &IrohArgs) -> Result<String, String> {
    if !is_iroh_url(url) {
        return Ok(url.to_owned());
    }
    #[cfg(not(feature = "iroh"))]
    {
        let _ = args;
        Err(NO_FEATURE.to_owned())
    }
    #[cfg(feature = "iroh")]
    start_gateway(url, args)
}

/// Start a gateway to `url` on loopback, on its own thread. Returns its
/// `http://` URL once it listens.
#[cfg(feature = "iroh")]
fn start_gateway(url: &str, args: &IrohArgs) -> Result<String, String> {
    let (ready, started) = std::sync::mpsc::channel::<Result<SocketAddr, String>>();
    let url = url.trim_end_matches('/').to_owned();
    let args = args.clone();
    std::thread::Builder::new()
        .name("iroh-gateway".to_owned())
        .spawn(move || {
            let runtime = match runtime() {
                Ok(runtime) => runtime,
                Err(err) => {
                    let _ = ready.send(Err(err));
                    return;
                }
            };
            runtime.block_on(async move {
                let setup = async {
                    let node = bind(&args, &url).await?;
                    let gateway = autumn_web::iroh::Gateway::new(node, &url)
                        .map_err(|err| err.to_string())?;
                    let listener =
                        tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
                            .await
                            .map_err(|err| format!("could not listen on loopback: {err}"))?;
                    let local = listener
                        .local_addr()
                        .map_err(|err| format!("could not read the local address: {err}"))?;
                    Ok::<_, String>((gateway, listener, local))
                };
                match setup.await {
                    Ok((gateway, listener, local)) => {
                        let _ = ready.send(Ok(local));
                        let _ = gateway.serve(listener, std::future::pending()).await;
                    }
                    Err(err) => {
                        let _ = ready.send(Err(err));
                    }
                }
            });
        })
        .map_err(|err| format!("could not start the iroh gateway: {err}"))?;
    let local = started
        .recv()
        .map_err(|_| "the iroh gateway stopped before it started".to_owned())??;
    Ok(format!("http://{local}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "af06a3e3291714e4f356c19c9b15cd1951ec6e6662aa77be07547f289383341d";

    fn args(relay: &[&str]) -> IrohArgs {
        IrohArgs {
            relay: relay.iter().map(|r| (*r).to_owned()).collect(),
            ..IrohArgs::default()
        }
    }

    fn config(args: &IrohArgs) -> Result<IrohConfig, String> {
        node_config(args, PathBuf::from("/tmp/cli.key"), "0.0.0.0:0")
    }

    #[test]
    fn an_iroh_url_is_known_by_its_scheme() {
        assert!(is_iroh_url(&format!("iroh://{ID}")));
        assert!(is_iroh_url(&format!("IROH://{ID}@127.0.0.1:7947/")));
        assert!(!is_iroh_url("http://localhost:3000"));
        assert!(!is_iroh_url("iroh:"));
    }

    #[test]
    fn the_key_flag_wins_over_the_default() {
        let flagged = IrohArgs {
            key: Some(PathBuf::from("/keys/ops.key")),
            ..IrohArgs::default()
        };
        assert_eq!(key_path(&flagged), Ok(PathBuf::from("/keys/ops.key")));
        assert_eq!(
            default_key_path(Path::new("/home/ops/.config")),
            PathBuf::from("/home/ops/.config/autumn/iroh/cli.key")
        );
    }

    #[test]
    fn the_node_dials_only_and_talks_to_no_third_party_by_default() {
        let config = config(&IrohArgs::default()).expect("valid");
        assert!(config.enabled);
        assert_eq!(config.secret_key_path, PathBuf::from("/tmp/cli.key"));
        assert_eq!(config.bind_addr, "0.0.0.0:0");
        assert_eq!(config.relay, IrohRelayMode::Disabled);
        assert!(config.relay_urls.is_empty());
        assert_eq!(config.address_lookup, IrohAddressLookup::Static);
        assert!(config.allowed_peers.is_empty());
        assert!(!config.serve_app);
        assert!(!config.allow_readable_secret_key);
    }

    #[test]
    fn an_ipv6_peer_address_binds_ipv6() {
        assert_eq!(
            bind_addr_for(&format!("iroh://{ID}@[2001:db8::1]:7947/")),
            "[::]:0"
        );
        assert_eq!(bind_addr_for(&format!("{ID}@[::1]:7947")), "[::]:0");
        assert_eq!(
            bind_addr_for(&format!("iroh://{ID}@10.0.0.5:7947")),
            "0.0.0.0:0"
        );
        assert_eq!(bind_addr_for(ID), "0.0.0.0:0");
        let config = node_config(
            &IrohArgs::default(),
            PathBuf::from("/tmp/cli.key"),
            "[::]:0",
        )
        .expect("valid");
        assert_eq!(config.bind_addr, "[::]:0");
    }

    #[test]
    fn a_relay_is_disabled_n0_or_urls() {
        assert_eq!(
            config(&args(&["disabled"])).expect("valid").relay,
            IrohRelayMode::Disabled
        );
        assert_eq!(
            config(&args(&["n0"])).expect("valid").relay,
            IrohRelayMode::N0
        );
        let custom =
            config(&args(&["https://relay.example", "https://relay2.example"])).expect("valid");
        assert_eq!(custom.relay, IrohRelayMode::Custom);
        assert_eq!(
            custom.relay_urls,
            vec![
                "https://relay.example".to_owned(),
                "https://relay2.example".to_owned()
            ]
        );
        assert!(config(&args(&["n0", "https://relay.example"])).is_err());
        assert!(config(&args(&["disabled", "n0"])).is_err());
        assert!(config(&args(&["ftp://relay.example"])).is_err());
    }

    #[test]
    fn an_http_relay_needs_the_opt_in() {
        let mut plain = args(&["http://127.0.0.1:3340"]);
        assert!(config(&plain).is_err());
        plain.allow_http_relay = true;
        assert_eq!(config(&plain).expect("valid").relay, IrohRelayMode::Custom);
    }

    #[test]
    fn n0_dns_is_an_opt_in() {
        let lookup = IrohArgs {
            n0_dns: true,
            ..IrohArgs::default()
        };
        assert_eq!(
            config(&lookup).expect("valid").address_lookup,
            IrohAddressLookup::N0Dns
        );
    }

    #[test]
    fn the_gateway_listens_on_loopback_unless_allowed() {
        let addr = |text: &str| text.parse::<SocketAddr>().expect("an address");
        assert!(check_listen(addr("127.0.0.1:7070"), false).is_ok());
        assert!(check_listen(addr("[::1]:7070"), false).is_ok());
        let refused = check_listen(addr("0.0.0.0:7070"), false).expect_err("not loopback");
        assert!(refused.contains("--allow-non-loopback"), "{refused}");
        assert!(check_listen(addr("10.0.0.4:7070"), false).is_err());
        assert!(check_listen(addr("0.0.0.0:7070"), true).is_ok());
    }

    #[test]
    fn an_http_url_is_used_as_it_is() {
        assert_eq!(
            local_url("http://localhost:3000", &IrohArgs::default()),
            Ok("http://localhost:3000".to_owned())
        );
    }

    #[cfg(not(feature = "iroh"))]
    #[test]
    fn without_the_feature_iroh_says_how_to_get_it() {
        let err = local_url(&format!("iroh://{ID}"), &IrohArgs::default())
            .expect_err("needs the feature");
        assert!(err.contains("--features iroh"), "{err}");
        let err = run(IrohCommands::Id {
            iroh: IrohArgs::default(),
        })
        .expect_err("needs the feature");
        assert!(err.contains("--features iroh"), "{err}");
    }

    #[cfg(feature = "iroh")]
    #[test]
    fn the_endpoint_id_is_stable_and_the_key_is_owner_only() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let args = IrohArgs {
            key: Some(dir.path().join("iroh").join("cli.key")),
            ..IrohArgs::default()
        };
        let first = endpoint_id(&args).expect("an id");
        let second = endpoint_id(&args).expect("an id");
        assert_eq!(first, second);
        assert_eq!(first.len(), 64);
        let key =
            std::fs::read_to_string(dir.path().join("iroh").join("cli.key")).expect("a key file");
        assert!(
            !key.contains(&first),
            "the file holds the secret, not the id"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(dir.path().join("iroh").join("cli.key"))
                .expect("a key file")
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[cfg(feature = "iroh")]
    #[test]
    fn an_iroh_url_becomes_the_url_of_a_local_gateway() {
        let dir = tempfile::tempdir().expect("a temp dir");
        // A peer that serves no app: the gateway answers 502 for it.
        let runtime = tokio::runtime::Runtime::new().expect("a runtime");
        let peer = runtime.block_on(async {
            autumn_web::iroh::IrohNode::bind(&IrohConfig {
                enabled: true,
                secret_key_path: dir.path().join("peer.key"),
                bind_addr: "127.0.0.1:0".to_owned(),
                ..IrohConfig::default()
            })
            .await
            .expect("a peer")
        });
        // The peer has no `h3` protocol, so the dial fails.
        let stop = tokio_util::sync::CancellationToken::new();
        runtime.spawn(peer.clone().run(stop.clone()));
        let args = IrohArgs {
            key: Some(dir.path().join("cli.key")),
            ..IrohArgs::default()
        };
        let url = format!(
            "iroh://{}@{}/",
            peer.id(),
            peer.direct_addr().expect("bound")
        );
        let local = local_url(&url, &args).expect("a gateway");
        assert!(local.starts_with("http://127.0.0.1:"), "{local}");
        let response = reqwest::blocking::Client::builder()
            .no_proxy()
            .timeout(std::time::Duration::from_secs(30))
            .build()
            .expect("a client")
            .get(format!("{local}/actuator/health"))
            .send()
            .expect("an answer");
        assert_eq!(response.status(), 502);
        assert!(
            response
                .text()
                .expect("a body")
                .starts_with("iroh gateway: ")
        );
        stop.cancel();
        runtime.block_on(peer.close());
    }

    #[cfg(feature = "iroh")]
    #[test]
    fn an_iroh_url_with_a_path_is_refused() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let args = IrohArgs {
            key: Some(dir.path().join("cli.key")),
            ..IrohArgs::default()
        };
        assert!(local_url(&format!("iroh://{ID}/actuator"), &args).is_err());
    }
}
