//! HTTP/3 and iroh checks.

use super::runtime_sources::{any_tls_env_var_set_in, resolve_active_profiles};
use super::toml_sources::{get_merged_toml_table_runtime_with, resolve_config_path_manifest_aware};
use super::types::{CheckResult, CheckStatus};

/// The Linux `net.core.rmem_max` (bytes) that HTTP/3 needs.
///
/// quinn asks for a large UDP receive buffer. The Linux default (about
/// 208 KiB) caps it, so quinn logs a warning and drops packets under load.
pub const HTTP3_RMEM_MAX_RECOMMENDED: u64 = 7_500_000;

/// The resolved `[server.http3]` state for [`check_http3_impl`]. Built
/// offline from the merged config, the env, and `/proc`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Http3DoctorData {
    /// `[server.http3] enabled`.
    pub enabled: bool,
    /// `[server.tls]` (or a `AUTUMN_SERVER__TLS__*` env var) is set.
    pub tls_configured: bool,
    /// The TCP port the app listens on, with or without HTTP/3.
    pub tcp_port: u16,
    /// The UDP port h3 binds.
    pub udp_port: u16,
    /// `net.core.rmem_max`. `None` when it cannot be read (not Linux).
    pub rmem_max: Option<u64>,
}

/// Grade `[server.http3]` (pure, injectable for tests).
///
/// - Off → **Pass**.
/// - On without `[server.tls]` → **Fail** (the app refuses to boot).
/// - On with a small Linux `net.core.rmem_max` → **Warn**.
/// - Otherwise → **Pass**, with a reminder to open the UDP port.
#[must_use]
pub fn check_http3_impl(data: &Http3DoctorData) -> CheckResult {
    if !data.enabled {
        return CheckResult {
            name: "http3",
            status: CheckStatus::Pass,
            detail: Some("[server.http3] is off".into()),
            hint: None,
        };
    }
    if !data.tls_configured {
        return CheckResult {
            name: "http3",
            status: CheckStatus::Fail,
            detail: Some("[server.http3] enabled = true needs [server.tls]".into()),
            hint: Some("Configure [server.tls], or set [server.http3] enabled = false"),
        };
    }
    if let Some(rmem_max) = data.rmem_max.filter(|v| *v < HTTP3_RMEM_MAX_RECOMMENDED) {
        return CheckResult {
            name: "http3",
            status: CheckStatus::Warn,
            detail: Some(format!(
                "net.core.rmem_max is {rmem_max} bytes; HTTP/3 needs at least \
                 {HTTP3_RMEM_MAX_RECOMMENDED}"
            )),
            hint: Some(
                "Run `sysctl -w net.core.rmem_max=7500000 net.core.wmem_max=7500000` and add \
                 both keys to /etc/sysctl.d/. Else quinn drops UDP packets under load",
            ),
        };
    }
    CheckResult {
        name: "http3",
        status: CheckStatus::Pass,
        detail: Some(format!(
            "HTTP/3 on UDP {}; make sure this UDP port is open end to end",
            data.udp_port
        )),
        hint: None,
    }
}

/// Pure core of [`resolve_http3_doctor_data`]. The env wins over the TOML,
/// as at runtime.
pub(super) fn http3_doctor_data_from(
    merged: &toml::Table,
    env: &dyn autumn_web::config::Env,
    rmem_max: Option<u64>,
) -> Http3DoctorData {
    let server = merged.get("server").and_then(toml::Value::as_table);
    let h3 = server
        .and_then(|s| s.get("http3"))
        .and_then(toml::Value::as_table);
    let env_bool = |key: &str| match env.var(key).ok().as_deref() {
        Some("true" | "1") => Some(true),
        Some("false" | "0") => Some(false),
        _ => None,
    };
    // As the runtime parses them: no trim, and an invalid value keeps the TOML.
    let env_port = |key: &str| env.var(key).ok().and_then(|v| v.parse::<u16>().ok());
    let toml_port = |table: Option<&toml::Table>, key: &str| {
        table
            .and_then(|t| t.get(key))
            .and_then(toml::Value::as_integer)
            .and_then(|v| u16::try_from(v).ok())
    };
    let enabled = env_bool("AUTUMN_SERVER__HTTP3__ENABLED").unwrap_or_else(|| {
        h3.and_then(|t| t.get("enabled"))
            .and_then(toml::Value::as_bool)
            .unwrap_or(false)
    });
    let tcp_port = env_port("AUTUMN_SERVER__PORT")
        .or_else(|| toml_port(server, "port"))
        .unwrap_or(3000);
    // An empty `AUTUMN_SERVER__HTTP3__PORT` clears the TOML port.
    let h3_port = match env.var("AUTUMN_SERVER__HTTP3__PORT").ok().as_deref() {
        Some("") => None,
        Some(value) => value.parse::<u16>().ok().or_else(|| toml_port(h3, "port")),
        None => toml_port(h3, "port"),
    };
    let udp_port = h3_port.unwrap_or(tcp_port);
    let tls_configured =
        server.is_some_and(|s| s.contains_key("tls")) || any_tls_env_var_set_in(env);
    Http3DoctorData {
        enabled,
        tls_configured,
        tcp_port,
        udp_port,
        rmem_max,
    }
}

/// Resolve `[server.http3]` from the active profile's merged config, the
/// `.env` overlay, and `/proc/sys/net/core/rmem_max`.
pub(super) fn resolve_http3_doctor_data() -> Http3DoctorData {
    let (canonical, selected, _) = resolve_active_profiles();
    let merged = get_merged_toml_table_runtime_with(
        &canonical,
        &selected,
        resolve_config_path_manifest_aware,
    );
    let env: Box<dyn autumn_web::config::Env> =
        match autumn_web::dotenv::os_env_with_dotenv_for_profile(&canonical) {
            Ok(e) => Box::new(e),
            Err(_) => Box::new(autumn_web::config::OsEnv),
        };
    let rmem_max = std::fs::read_to_string("/proc/sys/net/core/rmem_max")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok());
    http3_doctor_data_from(&merged, env.as_ref(), rmem_max)
}

/// The state of the `[iroh]` secret key file, read offline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IrohKeyFile {
    /// No file yet. The app creates it on first boot.
    Missing,
    /// The file holds a key, and only its owner can read it.
    Ok,
    /// Group or others can read the file. The permission bits.
    Exposed(u32),
    /// The file does not hold 32 bytes or 64 hex characters.
    NotAKey,
    /// The file exists, but doctor cannot read it.
    Unreadable,
}

/// The resolved `[iroh]` state for [`check_iroh_impl`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IrohDoctorData {
    /// `[iroh] enabled`.
    pub enabled: bool,
    /// `[iroh] relay`.
    pub relay: String,
    /// `[iroh] address_lookup`.
    pub address_lookup: String,
    /// The secret key file.
    pub key_file: IrohKeyFile,
    /// `[iroh] allow_readable_secret_key`.
    pub allow_readable_secret_key: bool,
    /// `[iroh] allowed_peers` is not empty.
    pub has_allowed_peers: bool,
    /// How the app is served over iroh.
    pub app: IrohAppAccess,
    /// How the cluster uses iroh.
    pub cluster: IrohClusterAccess,
}

/// The `[iroh]` keys that serve the app.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct IrohAppAccess {
    /// `[iroh] serve_app`.
    pub serve: bool,
    /// `[iroh] serve_app_to_any_peer`.
    pub to_any_peer: bool,
}

/// The `[cluster]` keys that apply to iroh.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct IrohClusterAccess {
    /// `[cluster] enabled = true` with `transport = "iroh"`.
    pub uses_iroh: bool,
    /// `[cluster] accept_any_iroh_peer`, with the cluster on iroh.
    pub accepts_any_peer: bool,
    /// `[cluster] seed_peers` is not empty.
    pub has_seeds: bool,
}

/// A warning and its hint.
pub(super) type IrohWarning = (String, &'static str);

/// Grade `[iroh]` (pure, injectable for tests).
///
/// - `serve_app` with no `allowed_peers` and no `serve_app_to_any_peer` →
///   **Fail**. Boot checks `[iroh]` also when it is off.
/// - A cluster on iroh with `[iroh]` off → **Fail** (boot refuses it).
/// - Off → **Pass**.
/// - A relay that is not valid → **Fail** (boot refuses it).
/// - A key file that others can read, or that holds no key → **Fail** (boot
///   refuses it).
/// - Else each of these gives a **Warn**, and the detail names all of them:
///   - a key file that doctor cannot read, or one that others can read with
///     `allow_readable_secret_key`;
///   - the app or the cluster accepts any peer, with no `allowed_peers`;
///   - a cluster on iroh that admits no peer: no seeds, no `allowed_peers`
///     and no `accept_any_iroh_peer`.
///
///   A warning also shows the relay and lookup modes.
/// - Otherwise → **Pass**, with the relay and lookup modes.
#[must_use]
pub fn check_iroh_impl(data: &IrohDoctorData) -> CheckResult {
    let result = |status, detail: String, hint| CheckResult {
        name: "iroh",
        status,
        detail: Some(detail),
        hint,
    };
    if data.app.serve && !data.has_allowed_peers && !data.app.to_any_peer {
        return result(
            CheckStatus::Fail,
            "[iroh] serve_app needs allowed_peers; boot refuses it".into(),
            Some(
                "Set [iroh] allowed_peers to the endpoint ids that may call the app, \
                 or set serve_app_to_any_peer = true",
            ),
        );
    }
    if !data.enabled {
        if data.cluster.uses_iroh {
            return result(
                CheckStatus::Fail,
                "[cluster] transport = \"iroh\" needs [iroh] enabled = true".into(),
                Some("Set [iroh] enabled = true, or set [cluster] transport = \"tcp\""),
            );
        }
        return result(CheckStatus::Pass, "[iroh] is off".into(), None);
    }
    if data.relay == "invalid" {
        return result(
            CheckStatus::Fail,
            "[iroh] relay is not valid; boot refuses it".into(),
            Some("Set [iroh] relay to \"disabled\", \"n0\", or a list of relay URLs"),
        );
    }
    let modes = format!(
        "relay = {}, address_lookup = {}",
        data.relay, data.address_lookup
    );
    let mut warnings = match iroh_key_file_grade(data) {
        Ok(warning) => warning.into_iter().collect::<Vec<_>>(),
        Err(fail) => return fail,
    };
    warnings.extend(iroh_access_warnings(data));
    if let Some((_, hint)) = warnings.first() {
        let hint = *hint;
        let mut detail = warnings
            .into_iter()
            .map(|(text, _)| text)
            .collect::<Vec<_>>();
        detail.push(modes);
        return result(CheckStatus::Warn, detail.join("; "), Some(hint));
    }
    let key = if data.key_file == IrohKeyFile::Missing {
        "key file is created on first boot"
    } else {
        "key file is owner-only"
    };
    let reach = if data.relay == "disabled" {
        "; with no relay, peers need a direct address"
    } else {
        ""
    };
    result(
        CheckStatus::Pass,
        format!("iroh on, {modes}; {key}{reach}"),
        None,
    )
}

/// Grade the key file: `Err` for a failure, else an optional warning.
pub(super) fn iroh_key_file_grade(
    data: &IrohDoctorData,
) -> Result<Option<IrohWarning>, CheckResult> {
    let fail = |detail: String, hint| CheckResult {
        name: "iroh",
        status: CheckStatus::Fail,
        detail: Some(detail),
        hint: Some(hint),
    };
    match data.key_file {
        IrohKeyFile::Exposed(mode) if data.allow_readable_secret_key => Ok(Some((
            format!(
                "the [iroh] secret key file has mode {mode:o}; allow_readable_secret_key \
                 lets it through"
            ),
            "Mount the key with mode 0600 and remove allow_readable_secret_key",
        ))),
        IrohKeyFile::Exposed(mode) => Err(fail(
            format!("the [iroh] secret key file has mode {mode:o}; others can access it"),
            "Run `chmod 600` on [iroh] secret_key_path; the key is the node's identity. \
             For a secret volume, set [iroh] allow_readable_secret_key = true",
        )),
        IrohKeyFile::NotAKey => Err(fail(
            "the [iroh] secret key file does not hold 32 bytes or 64 hex characters".into(),
            "Remove the file to make a new identity, or restore the right file",
        )),
        IrohKeyFile::Unreadable => Ok(Some((
            "doctor cannot read the [iroh] secret key file".into(),
            "Run doctor as the user that runs the app",
        ))),
        IrohKeyFile::Missing | IrohKeyFile::Ok => Ok(None),
    }
}

/// The warnings for who may connect. `allowed_peers` silences them all.
pub(super) fn iroh_access_warnings(data: &IrohDoctorData) -> Vec<IrohWarning> {
    const ALLOW_LIST: &str = "Set [iroh] allowed_peers to the endpoint ids that may connect";
    let mut warnings = Vec::new();
    if data.has_allowed_peers {
        return warnings;
    }
    if data.app.serve && data.app.to_any_peer {
        warnings.push((
            "[iroh] serves the app to any peer that can dial the endpoint".into(),
            ALLOW_LIST,
        ));
    }
    let cluster = data.cluster;
    if cluster.uses_iroh && cluster.accepts_any_peer {
        warnings.push((
            "the cluster accepts any iroh peer; only the MAC stops a stranger".into(),
            ALLOW_LIST,
        ));
    }
    if cluster.uses_iroh && !cluster.accepts_any_peer && !cluster.has_seeds {
        warnings.push((
            "the cluster has no seed_peers, so it admits no iroh peer".into(),
            "Add the other nodes to [cluster] seed_peers, and add this node to theirs",
        ));
    }
    warnings
}

/// Read the key file at `path` the way the app does.
pub(super) fn iroh_key_file_state(path: &std::path::Path) -> IrohKeyFile {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return IrohKeyFile::Missing,
        Err(_) => return IrohKeyFile::Unreadable,
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        if let Ok(meta) = std::fs::metadata(path) {
            let mode = meta.permissions().mode() & 0o777;
            if mode & 0o077 != 0 {
                return IrohKeyFile::Exposed(mode);
            }
        }
    }
    let hex_key = std::str::from_utf8(&bytes)
        .ok()
        .map(str::trim)
        .is_some_and(|text| text.len() == 64 && text.bytes().all(|b| b.is_ascii_hexdigit()));
    if bytes.len() == 32 || hex_key {
        IrohKeyFile::Ok
    } else {
        IrohKeyFile::NotAKey
    }
}

/// Pure core of [`resolve_iroh_doctor_data`]. The env wins over the TOML.
pub(super) fn iroh_doctor_data_from(
    merged: &toml::Table,
    env: &dyn autumn_web::config::Env,
    project_dir: &std::path::Path,
) -> IrohDoctorData {
    let iroh = merged.get("iroh").and_then(toml::Value::as_table);
    let cluster = merged.get("cluster").and_then(toml::Value::as_table);
    let env_bool = |key: &str| match env.var(key).ok().as_deref() {
        Some("true" | "1") => Some(true),
        Some("false" | "0") => Some(false),
        _ => None,
    };
    let toml_str = |table: Option<&toml::Table>, key: &str| {
        table
            .and_then(|t| t.get(key))
            .and_then(toml::Value::as_str)
            .map(ToOwned::to_owned)
    };
    let string = |env_key: &str, table, key: &str, default: &str| {
        env.var(env_key)
            .ok()
            .or_else(|| toml_str(table, key))
            .unwrap_or_else(|| default.to_owned())
    };
    // As the runtime parses an enum: an env value that is not in `allowed` is
    // ignored, and the TOML value stays. The first entry is the default.
    let choice = |env_key: &str, table, key: &str, allowed: &[&str]| {
        env.var(env_key)
            .ok()
            .filter(|value| allowed.contains(&value.as_str()))
            .or_else(|| toml_str(table, key))
            .unwrap_or_else(|| allowed.first().copied().unwrap_or_default().to_owned())
    };
    let toml_bool = |table: Option<&toml::Table>, key: &str| {
        table
            .and_then(|t| t.get(key))
            .and_then(toml::Value::as_bool)
            .unwrap_or(false)
    };
    let enabled = env_bool("AUTUMN_IROH__ENABLED").unwrap_or_else(|| toml_bool(iroh, "enabled"));
    let key_path = std::path::PathBuf::from(string(
        "AUTUMN_IROH__SECRET_KEY_PATH",
        iroh,
        "secret_key_path",
        ".autumn/iroh/secret.key",
    ));
    let key_path = if key_path.is_absolute() {
        key_path
    } else {
        project_dir.join(key_path)
    };
    let cluster_enabled =
        env_bool("AUTUMN_CLUSTER__ENABLED").unwrap_or_else(|| toml_bool(cluster, "enabled"));
    let transport = choice(
        "AUTUMN_CLUSTER__TRANSPORT",
        cluster,
        "transport",
        &["tcp", "iroh"],
    );
    let allow_readable_secret_key = env_bool("AUTUMN_IROH__ALLOW_READABLE_SECRET_KEY")
        .unwrap_or_else(|| toml_bool(iroh, "allow_readable_secret_key"));
    let flag = |env_key: &str, table, key: &str| {
        env_bool(env_key).unwrap_or_else(|| toml_bool(table, key))
    };
    let has_allowed_peers = has_list(env, "AUTUMN_IROH__ALLOWED_PEERS", iroh, "allowed_peers");
    let uses_iroh = cluster_enabled && transport == "iroh";
    IrohDoctorData {
        enabled,
        relay: iroh_relay_mode(env, iroh),
        address_lookup: choice(
            "AUTUMN_IROH__ADDRESS_LOOKUP",
            iroh,
            "address_lookup",
            &["static", "n0-dns"],
        ),
        allow_readable_secret_key,
        key_file: if enabled {
            iroh_key_file_state(&key_path)
        } else {
            IrohKeyFile::Missing
        },
        has_allowed_peers,
        app: IrohAppAccess {
            serve: flag("AUTUMN_IROH__SERVE_APP", iroh, "serve_app"),
            to_any_peer: flag(
                "AUTUMN_IROH__SERVE_APP_TO_ANY_PEER",
                iroh,
                "serve_app_to_any_peer",
            ),
        },
        cluster: IrohClusterAccess {
            uses_iroh,
            accepts_any_peer: uses_iroh
                && flag(
                    "AUTUMN_CLUSTER__ACCEPT_ANY_IROH_PEER",
                    cluster,
                    "accept_any_iroh_peer",
                ),
            has_seeds: has_list(env, "AUTUMN_CLUSTER__SEED_PEERS", cluster, "seed_peers"),
        },
    }
}

/// The `[iroh] relay` mode, as boot reads and checks it: the TOML relay
/// keys, then their env overrides, then the relay rules of
/// `IrohConfig::validate`. A relay that boot refuses gives `invalid`.
pub(super) fn iroh_relay_mode(
    env: &dyn autumn_web::config::Env,
    iroh: Option<&toml::Table>,
) -> String {
    use autumn_web::config::{AutumnConfig, IrohConfig, read_iroh_relay};
    // The override below only warns on a value it cannot read. The loader
    // refuses it, unless it is blank.
    if env
        .var("AUTUMN_IROH__RELAY")
        .is_ok_and(|value| !value.trim().is_empty() && read_iroh_relay(&value).is_err())
    {
        return "invalid".to_owned();
    }
    let mut keys = toml::Table::new();
    for key in ["relay", "relay_urls", "allow_http_relay"] {
        if let Some(value) = iroh.and_then(|t| t.get(key)) {
            keys.insert(key.to_owned(), value.clone());
        }
    }
    let mut root = toml::Table::new();
    root.insert("iroh".to_owned(), toml::Value::Table(keys));
    let Ok(mut config) = toml::Value::Table(root).try_into::<AutumnConfig>() else {
        return "invalid".to_owned();
    };
    config.apply_env_overrides_with_env(env);
    let relay = IrohConfig {
        relay: config.iroh.relay,
        relay_urls: config.iroh.relay_urls,
        allow_http_relay: config.iroh.allow_http_relay,
        ..IrohConfig::default()
    };
    if relay.validate().is_err() {
        return "invalid".to_owned();
    }
    relay.relay.as_str().to_owned()
}

/// Whether a list key has an entry. The env form is a CSV, and it wins over
/// the TOML array.
pub(super) fn has_list(
    env: &dyn autumn_web::config::Env,
    env_key: &str,
    table: Option<&toml::Table>,
    key: &str,
) -> bool {
    env.var(env_key).ok().map_or_else(
        || {
            table
                .and_then(|t| t.get(key))
                .and_then(toml::Value::as_array)
                .is_some_and(|list| !list.is_empty())
        },
        |list| list.split(',').any(|entry| !entry.trim().is_empty()),
    )
}

/// Resolve `[iroh]` from the active profile's merged config and the `.env`
/// overlay.
pub(super) fn resolve_iroh_doctor_data() -> IrohDoctorData {
    let (canonical, selected, _) = resolve_active_profiles();
    let merged = get_merged_toml_table_runtime_with(
        &canonical,
        &selected,
        resolve_config_path_manifest_aware,
    );
    let env: Box<dyn autumn_web::config::Env> =
        match autumn_web::dotenv::os_env_with_dotenv_for_profile(&canonical) {
            Ok(e) => Box::new(e),
            Err(_) => Box::new(autumn_web::config::OsEnv),
        };
    let project_dir = std::env::current_dir().unwrap_or_default();
    iroh_doctor_data_from(&merged, env.as_ref(), &project_dir)
}
