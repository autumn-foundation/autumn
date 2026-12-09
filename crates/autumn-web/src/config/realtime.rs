//! The channel, cluster and iroh sections.

use serde::Deserialize;

use super::FeatureBuild;
use super::error::ConfigError;

/// Real-time channel backend selection.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChannelBackend {
    /// In-process Tokio broadcast channels. Default, zero config.
    #[serde(alias = "local", alias = "memory")]
    #[default]
    InProcess,
    /// Redis pub/sub fan-out across application replicas.
    Redis,
}

impl ChannelBackend {
    /// Parse an environment variable value for channel backend selection.
    #[must_use]
    pub fn from_env_value(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "in_process" | "in-process" | "local" | "memory" => Some(Self::InProcess),
            "redis" => Some(Self::Redis),
            _ => None,
        }
    }
}

/// `[realtime]` — limits for WebSocket connections (issue #3065).
///
/// The limits apply to every `#[ws]` route and to
/// [`crate::ws::WebSocketUpgrade`]. Every key is optional. When a key is not
/// set, the socket applies no limit for it. The `prod` profile sets safe
/// values for the message size, ping and idle keys.
///
/// ```toml
/// [realtime]
/// max_connections = 5000
/// max_message_bytes = 1048576
/// ping_interval_ms = 30000
/// idle_timeout_ms = 120000
/// ```
#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
pub struct RealtimeConfig {
    /// Maximum open WebSocket connections per process. An upgrade above the
    /// limit gets `503` with `Retry-After`. `None` or `0` disables it.
    #[serde(default)]
    pub max_connections: Option<usize>,

    /// Maximum size of one received message, in bytes. A larger message
    /// closes the socket with code `1009`. `None` keeps the 64 MiB default.
    #[serde(default)]
    pub max_message_bytes: Option<usize>,

    /// Interval between server pings. `None` or `0` disables pings.
    #[serde(default)]
    pub ping_interval_ms: Option<u64>,

    /// Close a socket with code `1001` when no complete message arrives for
    /// this long. Pings and pongs count. `None` or `0` disables it.
    #[serde(default)]
    pub idle_timeout_ms: Option<u64>,
}

impl RealtimeConfig {
    /// Reject values the server cannot use.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError::Validation`] when `max_message_bytes` is `0`.
    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.max_message_bytes == Some(0) {
            return Err(ConfigError::Validation(
                "realtime.max_message_bytes must be greater than zero".to_owned(),
            ));
        }
        Ok(())
    }
}

/// Real-time channel runtime configuration.
#[derive(Debug, Clone, Deserialize)]
pub struct ChannelConfig {
    /// Runtime backend selection.
    #[serde(default)]
    pub backend: ChannelBackend,
    /// Per-topic broadcast ring buffer capacity.
    #[serde(default = "default_channel_capacity")]
    pub capacity: usize,
    /// Per-topic replay ring buffer capacity (`N`).
    ///
    /// Number of most-recent events retained per topic for `Last-Event-ID`
    /// replay via [`crate::sse::stream_resumable`]. Memory is `O(N)` per topic
    /// regardless of throughput.
    #[serde(default = "default_channel_replay_buffer")]
    pub replay_buffer: usize,
    /// Redis backend options.
    #[serde(default)]
    pub redis: ChannelRedisConfig,
}

impl Default for ChannelConfig {
    fn default() -> Self {
        Self {
            backend: ChannelBackend::default(),
            capacity: default_channel_capacity(),
            replay_buffer: default_channel_replay_buffer(),
            redis: ChannelRedisConfig::default(),
        }
    }
}

/// Redis channel backend configuration.
#[derive(Debug, Clone, Deserialize)]
pub struct ChannelRedisConfig {
    /// Redis URL used when `channels.backend = "redis"`.
    #[serde(default)]
    pub url: Option<String>,
    /// Redis pub/sub channel prefix.
    #[serde(default = "default_channels_redis_prefix")]
    pub key_prefix: String,
}

impl Default for ChannelRedisConfig {
    fn default() -> Self {
        Self {
            url: None,
            key_prefix: default_channels_redis_prefix(),
        }
    }
}

pub(super) const fn default_channel_capacity() -> usize {
    32
}

pub(super) const fn default_channel_replay_buffer() -> usize {
    256
}

pub(super) fn default_channels_redis_prefix() -> String {
    "autumn:channels".to_owned()
}

// ── Cluster configuration ────────────────────────────────────────────────────

/// Embedded self-clustering control plane (`[cluster]` section, issue #1762).
///
/// Off by default. When enabled, the node binds a small authenticated gossip
/// listener, discovers the peers named in `seed_peers`, and exposes a
/// cluster-wide counter through `autumn_web::cluster::ClusterHandle`. No
/// external coordination service is involved — see `docs/guide/clustering.md`.
///
/// `enabled = true` needs the `cluster` feature. The section parses without
/// it, and boot fails.
///
/// The transport is **authenticated (HMAC-SHA256), not encrypted**: run it on a
/// trusted network.
///
/// Unrelated to [`crate::sharding`]'s database-"cluster" vocabulary.
///
/// # Examples
///
/// ```toml
/// [cluster]
/// enabled = true
/// secret = "a-shared-secret-at-least-16-bytes"
/// bind_addr = "0.0.0.0:7946"
/// advertise_addr = "10.0.0.4:7946"
/// seed_peers = ["10.0.0.5:7946"]
/// ```
#[derive(Debug, Clone, Deserialize)]
pub struct ClusterConfig {
    /// Master switch. When `false` (the default) nothing is bound, nothing is
    /// spawned, and `state.extension::<ClusterHandle>()` is `None`.
    #[serde(default)]
    pub enabled: bool,

    /// Shared secret every member signs its frames with (minimum 16 bytes).
    ///
    /// Stored as a [`secrecy::SecretString`] so the raw value is redacted from
    /// `Debug` output and zeroized on drop. Call
    /// [`secrecy::ExposeSecret::expose_secret`] at the point of use.
    #[serde(default)]
    pub secret: Option<secrecy::SecretString>,

    /// Cluster name. Signed into every frame, so two clusters that share a
    /// secret still refuse each other's traffic.
    #[serde(default = "default_cluster_name")]
    pub cluster_name: String,

    /// Address the cluster listener binds. Port `0` takes an OS-assigned
    /// ephemeral port, readable back through `ClusterHandle::local_addr`.
    #[serde(default = "default_cluster_bind_addr")]
    pub bind_addr: String,

    /// Address advertised to peers when it differs from `bind_addr` (NAT,
    /// container port mapping). Defaults to the bound address.
    #[serde(default)]
    pub advertise_addr: Option<String>,

    /// Peer addresses to dial on startup. One reachable seed is enough.
    #[serde(default)]
    pub seed_peers: Vec<String>,

    /// Explicit node id. Entropy-derived when absent (never hostname-derived).
    #[serde(default)]
    pub node_id: Option<String>,

    /// Base interval between state pushes, in milliseconds. The push is also
    /// the heartbeat, so this is the failure-detector's sampling rate.
    #[serde(default = "default_cluster_push_interval_ms")]
    pub push_interval_ms: u64,

    /// How long without a push before a peer is suspected, in milliseconds.
    /// Must be at least three push intervals (anti-flap hysteresis).
    #[serde(default = "default_cluster_suspicion_timeout_ms")]
    pub suspicion_timeout_ms: u64,

    /// How nodes reach each other: `"tcp"` (the default) or `"iroh"`.
    ///
    /// With `"iroh"`, the node uses the `[iroh]` endpoint. `seed_peers` are
    /// `<endpoint-id>` or `<endpoint-id>@<ip:port>`. `bind_addr` is not used.
    /// `advertise_addr`, when set, is the direct `ip:port` that peers dial.
    #[serde(default)]
    pub transport: ClusterTransport,

    /// With `transport = "iroh"`: accept a connection from any endpoint id.
    /// The MAC check on each frame still applies. Off by default: the node
    /// accepts only its seeds and the members that it has learned. When
    /// `[iroh] allowed_peers` is set, the node accepts only that list, and
    /// this key has no effect.
    #[serde(default)]
    pub accept_any_iroh_peer: bool,
}

/// How cluster nodes reach each other.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ClusterTransport {
    /// One TCP listener, and peers dialed by `ip:port`.
    #[default]
    Tcp,
    /// The `[iroh]` endpoint, and peers dialed by endpoint id.
    Iroh,
}

impl std::str::FromStr for ClusterTransport {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "tcp" => Ok(Self::Tcp),
            "iroh" => Ok(Self::Iroh),
            other => Err(format!("unknown cluster transport {other:?}")),
        }
    }
}

pub(super) fn default_cluster_name() -> String {
    "autumn".to_owned()
}

pub(super) fn default_cluster_bind_addr() -> String {
    "127.0.0.1:0".to_owned()
}

pub(super) const fn default_cluster_push_interval_ms() -> u64 {
    500
}

pub(super) const fn default_cluster_suspicion_timeout_ms() -> u64 {
    2_500
}

/// Shortest secret accepted when `[cluster] enabled = true`.
pub const MIN_CLUSTER_SECRET_LEN: usize = 16;

/// Shortest push interval accepted, in milliseconds.
pub const MIN_CLUSTER_PUSH_INTERVAL_MS: u64 = 10;

/// The suspicion timeout must be at least this many push intervals.
pub const MIN_CLUSTER_SUSPICION_MULTIPLE: u64 = 3;

/// Longest `node_id` / `cluster_name` accepted, in bytes.
///
/// Both travel in every frame and are covered by the MAC, so the bound keeps
/// the fixed overhead of a state push small and predictable.
pub const MAX_CLUSTER_IDENT_LEN: usize = 64;

/// Separator between node id and incarnation in a counter cell key
/// (`"{node_id}#{incarnation}"`). Reserved: an id containing it would make
/// cell keys ambiguous, so validation refuses one.
pub const CLUSTER_CELL_KEY_SEPARATOR: char = '#';

/// Validate one identity string (`cluster.node_id`, `cluster.cluster_name`).
///
/// `field` is the dotted config path, used verbatim in the message so an
/// operator can fix the offending key without reading the source.
pub(super) fn validate_cluster_ident(field: &str, value: &str) -> Result<(), ConfigError> {
    if value.trim().is_empty() {
        return Err(ConfigError::Validation(format!(
            "{field} must not be empty: it identifies this node (or its cluster) in every frame"
        )));
    }
    let len = value.len();
    if len > MAX_CLUSTER_IDENT_LEN {
        return Err(ConfigError::Validation(format!(
            "{field} must be at most {MAX_CLUSTER_IDENT_LEN} bytes, got {len} ({value:?}); it \
             travels in every cluster frame and is covered by the MAC"
        )));
    }
    if value.contains(CLUSTER_CELL_KEY_SEPARATOR) {
        return Err(ConfigError::Validation(format!(
            "{field} must not contain {CLUSTER_CELL_KEY_SEPARATOR:?} ({value:?}): it separates \
             the node id from the incarnation in counter cell keys, and an id containing it \
             would make two different cells collide"
        )));
    }
    Ok(())
}

/// Parse a cluster address, rejecting anything that is not a `host:port` pair
/// with an IP literal (hostnames are never resolved).
pub(super) fn parse_cluster_addr(
    field: &str,
    value: &str,
) -> Result<std::net::SocketAddr, ConfigError> {
    value.parse::<std::net::SocketAddr>().map_err(|error| {
        ConfigError::Validation(format!(
            "{field} must be a socket address of the form host:port with an IP literal \
             (hostnames are not resolved), got {value:?}: {error}"
        ))
    })
}

/// Reject port `0` on an address somebody has to *dial*.
///
/// Port `0` is only meaningful on `bind_addr`, where it means "let the OS pick"
/// and the node then advertises the port it actually got. Everywhere else it is
/// undialable: a peer would connect to port 0 and fail forever, and the mistake
/// looks exactly like a network problem from the other side.
pub(super) fn reject_ephemeral_cluster_port(
    field: &str,
    value: &str,
    addr: std::net::SocketAddr,
) -> Result<(), ConfigError> {
    if addr.port() == 0 {
        return Err(ConfigError::Validation(format!(
            "{field} is {value:?}, which no peer can dial: port 0 means \"any free port\" and is \
             only meaningful on cluster.bind_addr, where the node advertises the port it was \
             actually given (see docs/guide/clustering.md)"
        )));
    }
    Ok(())
}

impl Default for ClusterConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            secret: None,
            cluster_name: default_cluster_name(),
            bind_addr: default_cluster_bind_addr(),
            advertise_addr: None,
            seed_peers: Vec::new(),
            node_id: None,
            push_interval_ms: default_cluster_push_interval_ms(),
            suspicion_timeout_ms: default_cluster_suspicion_timeout_ms(),
            transport: ClusterTransport::Tcp,
            accept_any_iroh_peer: false,
        }
    }
}

impl ClusterConfig {
    /// Refuse `enabled = true` in a build without the `cluster` feature.
    ///
    /// That build has no cluster runtime. A node that does not join is a
    /// fault, so boot fails and does not continue alone. Only boot calls
    /// this. `validate` does not, because the CLI reads the config of an
    /// app that it does not run.
    #[cfg_attr(
        all(feature = "cluster", not(test)),
        allow(dead_code, reason = "boot calls it only without the `cluster` feature")
    )]
    pub(crate) fn check_feature(enabled: bool, build: FeatureBuild) -> Result<(), ConfigError> {
        if enabled && build == FeatureBuild::Absent {
            return Err(ConfigError::Validation(
                "cluster.enabled is true, but this build does not have the `cluster` \
                 feature. Turn on the feature, or set cluster.enabled = false"
                    .to_owned(),
            ));
        }
        Ok(())
    }

    /// Fail fast on a `[cluster]` section that would boot an insecure or
    /// flapping cluster.
    ///
    /// Checked when `enabled` — these are about a node that will really bind
    /// and gossip:
    /// - `secret` must be present and at least 16 bytes. There is no lenient
    ///   unauthenticated mode.
    /// - The address peers are told to dial (`advertise_addr`, or `bind_addr`
    ///   when it is unset) must not be a wildcard: nobody can dial `0.0.0.0`.
    ///
    /// Checked always, enabled or not — a section that is wrong is wrong
    /// before the switch is flipped:
    /// - `push_interval_ms` must be at least 10ms.
    /// - `suspicion_timeout_ms` must be at least 3 × `push_interval_ms`: the
    ///   anti-flap hysteresis, below which one delayed push evicts a healthy
    ///   peer.
    /// - `bind_addr`, `advertise_addr` and every `seed_peers` entry must parse
    ///   as a [`std::net::SocketAddr`] (IP literal — hostnames are not
    ///   resolved). With `transport = "iroh"`, each seed is `<endpoint-id>` or
    ///   `<endpoint-id>@<ip:port>`, `bind_addr` is not checked, and
    ///   `advertise_addr` is a dialable `ip:port`.
    /// - `cluster_name`, and `node_id` when set, must be non-empty, at most 64
    ///   bytes, and free of the `#` counter cell-key separator.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError::Validation`] describing the first violated rule.
    pub fn validate(&self) -> Result<(), ConfigError> {
        // Operational rules: only meaningful for a node that will actually
        // bind and gossip.
        if self.enabled {
            self.validate_secret()?;
        }

        if self.push_interval_ms < MIN_CLUSTER_PUSH_INTERVAL_MS {
            return Err(ConfigError::Validation(format!(
                "cluster.push_interval_ms must be at least {MIN_CLUSTER_PUSH_INTERVAL_MS}ms, \
                 got {}",
                self.push_interval_ms
            )));
        }
        // Saturating: a push interval near u64::MAX would overflow the
        // multiply, and an overflow must not turn into an accidental pass.
        let min_suspicion = self
            .push_interval_ms
            .saturating_mul(MIN_CLUSTER_SUSPICION_MULTIPLE);
        if self.suspicion_timeout_ms < min_suspicion {
            return Err(ConfigError::Validation(format!(
                "cluster.suspicion_timeout_ms ({}) must be at least \
                 {MIN_CLUSTER_SUSPICION_MULTIPLE}x cluster.push_interval_ms ({}), i.e. at least \
                 {min_suspicion}ms: below that ratio one delayed push evicts a healthy peer and \
                 the view flaps",
                self.suspicion_timeout_ms, self.push_interval_ms
            )));
        }

        validate_cluster_ident("cluster.cluster_name", &self.cluster_name)?;
        if let Some(node_id) = self.node_id.as_deref() {
            validate_cluster_ident("cluster.node_id", node_id)?;
        }

        if self.transport == ClusterTransport::Iroh {
            return self.validate_iroh_addresses();
        }

        // `bind_addr` may keep port 0 — that is the documented "ephemeral bind"
        // spelling, read back through `ClusterHandle::local_addr`.
        let bind_addr = parse_cluster_addr("cluster.bind_addr", &self.bind_addr)?;
        let advertise_addr = match self.advertise_addr.as_deref() {
            Some(addr) => {
                let parsed = parse_cluster_addr("cluster.advertise_addr", addr)?;
                reject_ephemeral_cluster_port("cluster.advertise_addr", addr, parsed)?;
                parsed
            }
            None => bind_addr,
        };
        for (index, peer) in self.seed_peers.iter().enumerate() {
            let field = format!("cluster.seed_peers[{index}]");
            let parsed = parse_cluster_addr(&field, peer)?;
            reject_ephemeral_cluster_port(&field, peer, parsed)?;
        }

        // A wildcard bind is legal, advertising one is not: peers copy the
        // advertised address out of the pushed state and dial it verbatim.
        if self.enabled && advertise_addr.ip().is_unspecified() {
            let source = if self.advertise_addr.is_some() {
                "cluster.advertise_addr"
            } else {
                "cluster.bind_addr"
            };
            return Err(ConfigError::Validation(format!(
                "{source} advertises {advertise_addr}, which no peer can dial: binding a \
                 wildcard address is fine, but it requires an explicit, non-wildcard \
                 cluster.advertise_addr (see docs/guide/clustering.md)"
            )));
        }

        Ok(())
    }

    /// The addresses of an iroh cluster: seeds are iroh peer addresses, and
    /// `advertise_addr` is a direct `ip:port`.
    fn validate_iroh_addresses(&self) -> Result<(), ConfigError> {
        if let Some(addr) = self.advertise_addr.as_deref() {
            let parsed = parse_cluster_addr("cluster.advertise_addr", addr)?;
            reject_ephemeral_cluster_port("cluster.advertise_addr", addr, parsed)?;
            if parsed.ip().is_unspecified() {
                return Err(ConfigError::Validation(format!(
                    "cluster.advertise_addr is {addr:?}, which no peer can dial: give the \
                     public ip:port of the [iroh] endpoint, or leave it unset"
                )));
            }
        }
        for (index, peer) in self.seed_peers.iter().enumerate() {
            parse_iroh_peer(peer.trim()).map_err(|reason| {
                ConfigError::Validation(format!(
                    "cluster.seed_peers[{index}] is {peer:?}; with cluster.transport = \"iroh\" \
                     a seed is <endpoint-id> or <endpoint-id>@<ip:port>: {reason}"
                ))
            })?;
        }
        Ok(())
    }

    /// The shared HMAC key: required, and long enough to be a key.
    fn validate_secret(&self) -> Result<(), ConfigError> {
        let Some(secret) = self.secret.as_ref() else {
            return Err(ConfigError::Validation(
                "cluster.secret is required when cluster.enabled = true: the cluster transport \
                 is authenticated (HMAC-SHA256) and has no unauthenticated mode — set it with \
                 AUTUMN_CLUSTER__SECRET"
                    .to_owned(),
            ));
        };
        let len = secrecy::ExposeSecret::expose_secret(secret).len();
        if len < MIN_CLUSTER_SECRET_LEN {
            return Err(ConfigError::Validation(format!(
                "cluster.secret must be at least {MIN_CLUSTER_SECRET_LEN} bytes, got {len}: a \
                 short shared key is a guessable one, and every member signs every frame with it"
            )));
        }
        Ok(())
    }
}

// ── iroh configuration ───────────────────────────────────────────────────────

/// The `[iroh]` section: one iroh endpoint for the process.
///
/// iroh gives the process a QUIC endpoint whose address is an ed25519 public
/// key (an endpoint id). `enabled = true` needs the `iroh` feature.
///
/// The defaults talk to no third party: no relay and no address lookup. Peers
/// then dial `<endpoint-id>@<ip:port>`. To go through NAT, set a relay.
///
/// # Examples
///
/// ```toml
/// [iroh]
/// enabled = true
/// secret_key_path = "/var/lib/app/iroh.key"
/// bind_addr = "0.0.0.0:7947"
/// relay = ["https://relay.example.com"]
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "IrohConfigToml")]
#[allow(
    clippy::struct_excessive_bools,
    reason = "each bool is one independent TOML switch"
)]
pub struct IrohConfig {
    /// Master switch. When `false` (the default), nothing binds.
    pub enabled: bool,

    /// The file that holds the endpoint's secret key: its identity. Created
    /// with mode `0600` on first boot. A file that others can read is refused.
    pub secret_key_path: std::path::PathBuf,

    /// The UDP socket address to bind. Port `0` takes a free port.
    pub bind_addr: String,

    /// The relay servers: `"disabled"` (the default), `"n0"` (n0's public
    /// relays), or `"custom"` with `relay_urls`. In TOML, `relay` can also be
    /// relay URLs: one URL, comma-separated URLs, or a list. They go to
    /// `relay_urls`.
    pub relay: IrohRelayMode,

    /// The relay URLs when `relay = "custom"`. Each starts with `https://`.
    /// A URL list in `relay` fills it.
    pub relay_urls: Vec<String>,

    /// How peers find addresses: `"static"` (the default: from config) or
    /// `"n0-dns"` (publish to and resolve from the DNS of n0).
    pub address_lookup: IrohAddressLookup,

    /// Endpoint ids that may connect. Empty means no list.
    pub allowed_peers: Vec<String>,

    /// Boot with a secret key file that group or others can access, and log
    /// a warning. Off by default: such a file is refused. For a secret volume
    /// that cannot set mode `0600`.
    pub allow_readable_secret_key: bool,

    /// Accept `http://` relay URLs, for a local or test relay. Off by
    /// default: a relay URL must be `https://`.
    pub allow_http_relay: bool,

    /// Serve the app over the endpoint, as HTTP/3 on ALPN `h3`, to the peers
    /// in `allowed_peers`. Off by default.
    pub serve_app: bool,

    /// With `serve_app`, serve any peer that can dial the endpoint, with no
    /// `allowed_peers` list. Off by default.
    pub serve_app_to_any_peer: bool,
}

/// `[iroh]` as TOML writes it: `relay` can also hold the relay URLs.
#[derive(Deserialize)]
#[serde(expecting = "an [iroh] table")]
#[allow(
    clippy::struct_excessive_bools,
    reason = "each bool is one independent TOML switch"
)]
struct IrohConfigToml {
    #[serde(default)]
    enabled: bool,
    #[serde(default = "default_iroh_secret_key_path")]
    secret_key_path: std::path::PathBuf,
    #[serde(default = "default_iroh_bind_addr")]
    bind_addr: String,
    #[serde(default)]
    relay: Option<IrohRelaySetting>,
    #[serde(default)]
    relay_urls: Vec<String>,
    #[serde(default)]
    address_lookup: IrohAddressLookup,
    #[serde(default)]
    allowed_peers: Vec<String>,
    #[serde(default)]
    allow_readable_secret_key: bool,
    #[serde(default)]
    allow_http_relay: bool,
    #[serde(default)]
    serve_app: bool,
    #[serde(default)]
    serve_app_to_any_peer: bool,
}

/// The parsed TOML value of `relay`: the mode and the relay URLs.
///
/// A string is a mode or comma-separated URLs. A list holds URLs, or one
/// mode. A value that is not valid fails at `iroh.relay`.
struct IrohRelaySetting(IrohRelayMode, Vec<String>);

impl<'de> Deserialize<'de> for IrohRelaySetting {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Setting;

        impl<'de> serde::de::Visitor<'de> for Setting {
            type Value = IrohRelaySetting;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a relay mode, a relay URL, or a list of relay URLs")
            }

            fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Self::Value, E> {
                read_iroh_relay(value)
                    .map(|(mode, urls)| IrohRelaySetting(mode, urls))
                    .map_err(E::custom)
            }

            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Self::Value, A::Error> {
                let mut entries = Vec::new();
                while let Some(entry) = seq.next_element::<String>()? {
                    entries.push(entry);
                }
                parse_iroh_relay(&entries)
                    .map(|(mode, urls)| IrohRelaySetting(mode, urls))
                    .map_err(serde::de::Error::custom)
            }
        }

        deserializer.deserialize_any(Setting)
    }
}

impl TryFrom<IrohConfigToml> for IrohConfig {
    type Error = String;

    fn try_from(toml: IrohConfigToml) -> Result<Self, Self::Error> {
        let IrohRelaySetting(relay, urls) = toml
            .relay
            .unwrap_or(IrohRelaySetting(IrohRelayMode::Disabled, Vec::new()));
        if !urls.is_empty() && !toml.relay_urls.is_empty() {
            return Err(
                "iroh.relay has relay URLs, and iroh.relay_urls is set too. \
                 Put the URLs in one of the two keys"
                    .to_owned(),
            );
        }
        Ok(Self {
            enabled: toml.enabled,
            secret_key_path: toml.secret_key_path,
            bind_addr: toml.bind_addr,
            relay,
            relay_urls: if urls.is_empty() {
                toml.relay_urls
            } else {
                urls
            },
            address_lookup: toml.address_lookup,
            allowed_peers: toml.allowed_peers,
            allow_readable_secret_key: toml.allow_readable_secret_key,
            allow_http_relay: toml.allow_http_relay,
            serve_app: toml.serve_app,
            serve_app_to_any_peer: toml.serve_app_to_any_peer,
        })
    }
}

pub(super) fn default_iroh_secret_key_path() -> std::path::PathBuf {
    std::path::PathBuf::from(".autumn/iroh/secret.key")
}

pub(super) fn default_iroh_bind_addr() -> String {
    "0.0.0.0:0".to_owned()
}

impl Default for IrohConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            secret_key_path: default_iroh_secret_key_path(),
            bind_addr: default_iroh_bind_addr(),
            relay: IrohRelayMode::default(),
            relay_urls: Vec::new(),
            address_lookup: IrohAddressLookup::default(),
            allowed_peers: Vec::new(),
            allow_readable_secret_key: false,
            allow_http_relay: false,
            serve_app: false,
            serve_app_to_any_peer: false,
        }
    }
}

/// The relay servers of the `[iroh]` endpoint.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum IrohRelayMode {
    /// No relay. Peers need a direct address.
    #[default]
    Disabled,
    /// The public relays of n0 (`n0`).
    N0,
    /// The relays in `relay_urls`.
    Custom,
}

impl std::str::FromStr for IrohRelayMode {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "disabled" => Ok(Self::Disabled),
            "n0" => Ok(Self::N0),
            "custom" => Ok(Self::Custom),
            other => Err(format!("unknown iroh relay mode {other:?}")),
        }
    }
}

impl IrohRelayMode {
    /// The name of the mode, as config writes it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::N0 => "n0",
            Self::Custom => "custom",
        }
    }
}

/// Read a relay list: `disabled`, `n0`, or one or more relay URLs.
///
/// This is the form of `--iroh-relay`, and of `[iroh] relay` as a list.
/// Each entry is trimmed, and empty entries are skipped. An empty list gives
/// `disabled`. An entry that has `://` is a URL. [`IrohConfig::validate`]
/// checks each URL.
///
/// # Errors
///
/// Returns a message when the entries mix a mode and URLs, or when an entry
/// is not a mode or a URL.
pub fn parse_iroh_relay<S: AsRef<str>>(
    entries: &[S],
) -> Result<(IrohRelayMode, Vec<String>), String> {
    let entries: Vec<&str> = entries
        .iter()
        .map(|entry| entry.as_ref().trim())
        .filter(|entry| !entry.is_empty())
        .collect();
    match entries.as_slice() {
        [] | ["disabled"] => Ok((IrohRelayMode::Disabled, Vec::new())),
        ["n0"] => Ok((IrohRelayMode::N0, Vec::new())),
        urls => {
            if let Some(entry) = urls.iter().find(|url| !url.contains("://")) {
                return Err(format!(
                    "{entry:?} is not a relay URL. Use `disabled`, `n0`, or relay URLs, \
                     not a mix"
                ));
            }
            Ok((
                IrohRelayMode::Custom,
                urls.iter().map(|url| (*url).to_owned()).collect(),
            ))
        }
    }
}

/// Read one relay string: a mode (`custom` too), or comma-separated URLs.
///
/// # Errors
///
/// Returns a message when `value` is empty or not valid.
pub fn read_iroh_relay(value: &str) -> Result<(IrohRelayMode, Vec<String>), String> {
    if value.split(',').all(|entry| entry.trim().is_empty()) {
        return Err("the relay is empty".to_owned());
    }
    value.trim().parse::<IrohRelayMode>().map_or_else(
        |_| parse_iroh_relay(&value.split(',').collect::<Vec<_>>()),
        |mode| Ok((mode, Vec::new())),
    )
}

/// How the `[iroh]` endpoint finds the addresses of a peer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
pub enum IrohAddressLookup {
    /// Addresses come from config (`<endpoint-id>@<ip:port>`) and from
    /// connections that peers open.
    #[default]
    #[serde(rename = "static")]
    Static,
    /// Publish this endpoint's addresses to the DNS of n0, and resolve
    /// peers from it.
    #[serde(rename = "n0-dns")]
    N0Dns,
}

impl std::str::FromStr for IrohAddressLookup {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "static" => Ok(Self::Static),
            "n0-dns" => Ok(Self::N0Dns),
            other => Err(format!("unknown iroh address lookup {other:?}")),
        }
    }
}

/// Whether `value` is an endpoint id: 64 lowercase hex characters.
pub fn is_iroh_endpoint_id(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Parse an iroh peer address: `<endpoint-id>` or `<endpoint-id>@<ip:port>`.
///
/// The id is 64 lowercase hex characters, as iroh prints it. The address is
/// an IP literal; host names are not resolved.
///
/// # Errors
///
/// Returns a message when `value` has a different shape.
pub fn parse_iroh_peer(value: &str) -> Result<(&str, Option<std::net::SocketAddr>), String> {
    let (id, direct) = match value.split_once('@') {
        Some((id, direct)) => (id, Some(direct)),
        None => (value, None),
    };
    if !is_iroh_endpoint_id(id) {
        return Err(format!(
            "{id:?} is not an endpoint id (64 lowercase hex characters)"
        ));
    }
    // With the feature on, also check that the id is a real ed25519 key, so a
    // mistyped seed fails at boot and not at the first dial.
    #[cfg(feature = "iroh")]
    if let Err(err) = id.parse::<::iroh::PublicKey>() {
        return Err(format!("{id:?} is not an endpoint id: {err}"));
    }
    let direct = direct
        .map(|direct| {
            direct.parse::<std::net::SocketAddr>().map_err(|err| {
                format!("{direct:?} is not an ip:port (host names are not resolved): {err}")
            })
        })
        .transpose()?;
    Ok((id, direct))
}

impl IrohConfig {
    /// Refuse `enabled = true` in a build without the `iroh` feature.
    #[cfg_attr(
        all(feature = "iroh", not(test)),
        allow(dead_code, reason = "boot calls it only without the `iroh` feature")
    )]
    pub(crate) fn check_feature(enabled: bool, build: FeatureBuild) -> Result<(), ConfigError> {
        if enabled && build == FeatureBuild::Absent {
            return Err(ConfigError::Validation(
                "iroh.enabled is true, but this build does not have the `iroh` feature. \
                 Turn on the feature, or set iroh.enabled = false"
                    .to_owned(),
            ));
        }
        Ok(())
    }

    /// Check the shape of `[iroh]`.
    ///
    /// - `bind_addr` is an `ip:port`.
    /// - `relay = "custom"` needs `relay_urls`, each `https://`. `relay_urls`
    ///   with another relay mode is refused.
    /// - Each `allowed_peers` entry is an endpoint id.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError::Validation`] for the first rule that fails.
    pub fn validate(&self) -> Result<(), ConfigError> {
        self.bind_addr
            .parse::<std::net::SocketAddr>()
            .map_err(|err| {
                ConfigError::Validation(format!(
                    "iroh.bind_addr must be an ip:port (host names are not resolved), got {:?}: \
                     {err}",
                    self.bind_addr
                ))
            })?;
        let custom = self.relay == IrohRelayMode::Custom;
        if custom && self.relay_urls.is_empty() {
            return Err(ConfigError::Validation(
                "iroh.relay = \"custom\" needs at least one URL in iroh.relay_urls".to_owned(),
            ));
        }
        if !custom && !self.relay_urls.is_empty() {
            return Err(ConfigError::Validation(
                "iroh.relay_urls is set, but it is used only with iroh.relay = \"custom\""
                    .to_owned(),
            ));
        }
        for (index, url) in self.relay_urls.iter().enumerate() {
            let parsed = url::Url::parse(url).map_err(|err| {
                ConfigError::Validation(format!(
                    "iroh.relay_urls[{index}] (or iroh.relay) is not a URL, got {url:?}: {err}"
                ))
            })?;
            let scheme_ok = match parsed.scheme() {
                "https" => true,
                "http" => self.allow_http_relay,
                _ => false,
            };
            if !scheme_ok || parsed.host_str().is_none() {
                return Err(ConfigError::Validation(format!(
                    "iroh.relay_urls[{index}] (or iroh.relay) must start with https:// and name a \
                     host, got \
                     {url:?} (for a local relay over http://, set iroh.allow_http_relay = true)"
                )));
            }
        }
        if self.serve_app && self.allowed_peers.is_empty() && !self.serve_app_to_any_peer {
            return Err(ConfigError::Validation(
                "iroh.serve_app = true needs iroh.allowed_peers: the endpoint ids that may call \
                 the app. To serve any peer, set iroh.serve_app_to_any_peer = true"
                    .to_owned(),
            ));
        }
        for (index, peer) in self.allowed_peers.iter().enumerate() {
            if let Err(reason) = parse_iroh_peer(peer).and_then(|(_, direct)| {
                direct.map_or(Ok(()), |_| Err("an allowed peer has no address".to_owned()))
            }) {
                return Err(ConfigError::Validation(format!(
                    "iroh.allowed_peers[{index}] must be an endpoint id (64 lowercase hex \
                     characters), got {peer:?}: {reason}"
                )));
            }
        }
        Ok(())
    }
}

// ── Cache configuration ──────────────────────────────────────────────────────
