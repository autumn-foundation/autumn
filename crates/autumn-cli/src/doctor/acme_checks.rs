//! TLS mode, ACME config, CA root and stored certificate checks.

use std::fmt::Write as _;

use super::config_checks::TlsDoctorData;
use super::types::{CheckResult, CheckStatus};

/// Whether the static `[server.tls]` cert/key doctor check should run.
///
/// It runs whenever a genuine static cert/key pair is present. It is SKIPPED
/// only for an ACME-only deployment — `[server.tls.acme]` configured with no
/// static `cert_path`/`key_path` — because `resolve_tls_paths()` still sees the
/// enclosing `[server.tls]` table and would make `check_tls_impl` emit a
/// spurious "must set both `cert_path` and `key_path`" failure, even though the
/// runtime's `TlsConfig::validate()` accepts ACME-only. ACME deployments are
/// graded by the dedicated `acme_stored_cert`/`acme_ports`/`acme_dns` checks.
pub(super) const fn should_run_static_tls_check(
    acme_configured: bool,
    static_cert_key_present: bool,
) -> bool {
    static_cert_key_present || !acme_configured
}

/// Grade the static-vs-ACME TLS mode invariants, mirroring
/// [`autumn_web::config::TlsConfig::validate`] (pure; injectable for tests).
///
/// The runtime fails fast at boot when `[server.tls.acme]` is combined with a
/// static `cert_path`/`key_path` (mutually exclusive), and when only ONE of
/// `cert_path`/`key_path` is set (half pair). Doctor only used the static paths
/// to decide whether to run the static-cert check, so it could bless configs the
/// app won't start: a config with BOTH a valid static cert/key AND acme, or a
/// single static path plus acme. This grader replicates the same rules and
/// returns a `Fail` [`CheckResult`] for the offending combination, or `None` when
/// the mode is valid (ACME-only, static-only with both paths, or neither — TLS is
/// optional). Messages mirror `TlsConfig::validate`'s so the operator sees the
/// same guidance doctor and the runtime would give.
#[must_use]
pub fn check_tls_mode_impl(
    has_cert: bool,
    has_key: bool,
    acme_configured: bool,
) -> Option<CheckResult> {
    let static_configured = has_cert || has_key;
    match (static_configured, acme_configured) {
        (true, true) => Some(CheckResult {
            name: "tls_mode",
            status: CheckStatus::Fail,
            detail: Some(
                "[server.tls] sets a static cert_path/key_path AND [server.tls.acme]; choose \
                 exactly one — remove the static cert to use ACME, or remove [server.tls.acme] \
                 to serve the static certificate"
                    .into(),
            ),
            hint: Some(
                "Static TLS cert/key and [server.tls.acme] are mutually exclusive; configure \
                 exactly one",
            ),
        }),
        (true, false) if !(has_cert && has_key) => Some(CheckResult {
            name: "tls_mode",
            status: CheckStatus::Fail,
            detail: Some(
                "[server.tls] cert_path and key_path must be set together; set both, or \
                 configure [server.tls.acme] instead"
                    .into(),
            ),
            hint: Some("Set both cert_path and key_path"),
        }),
        _ => None,
    }
}

/// The resolved `[server.tls.acme]` inputs the doctor needs (issue #1608).
#[derive(Debug, Clone)]
pub struct AcmeDoctorConfig {
    /// Configured domains (first is used for active probes).
    pub domains: Vec<String>,
    /// Contact email registered with the ACME account. Empty when unset; the
    /// runtime `AcmeConfig::validate()` rejects a missing/blank value at boot, so
    /// doctor mirrors that as a FAIL.
    pub contact_email: String,
    /// Port to serve the HTTP-01 challenge on. Defaults to 80 when unset. The
    /// runtime `AcmeConfig::validate()` rejects `0` (it binds an ephemeral OS port
    /// the HTTP-01 validator can never reach), so doctor mirrors that as a FAIL.
    pub http_challenge_port: u16,
    /// Days-before-expiry renewal window. Defaults to 30 when unset. The runtime
    /// `AcmeConfig::validate()` rejects a value `>= 90` (the effective max cert
    /// lifetime): such a window keeps a freshly-issued cert perpetually "due",
    /// re-ordering every tick and burning CA rate limits — doctor mirrors that as
    /// a FAIL.
    pub renew_before_days: u32,
    /// Directory holding the stored account + certificates.
    pub cache_dir: std::path::PathBuf,
    /// The per-directory subdirectory label the runtime store namespaces
    /// certificates under (`{cache_dir}/{directory_label}/`). Derived from the
    /// configured `acme.directory`, matching `FsAcmeStore`. Falls back to the
    /// `staging` label when `directory` fails to deserialize (see
    /// [`directory_error`](Self::directory_error)); that path FAILs, so the label
    /// is unused.
    pub directory_label: String,
    /// The rendered invalid `acme.directory` value when it fails to deserialize
    /// as [`autumn_web::config::AcmeDirectory`] the way the runtime does (a typo
    /// like `directory = "prod"` or a malformed custom table). The runtime fails
    /// to boot on such a value, so doctor surfaces it as an `acme_config` FAIL
    /// instead of silently defaulting to staging. `None` when the directory is
    /// valid or unset (unset uses the runtime default, staging).
    pub directory_error: Option<String>,
    /// The rendered invalid `acme.http_challenge_port` value when it is PRESENT
    /// but does not deserialize as a `u16` the way the runtime's typed
    /// `AcmeConfig` does (out of range like `70000`/`-1`, or a non-integer like a
    /// quoted string). The runtime rejects such a value before boot, so doctor
    /// surfaces it as an `acme_config` FAIL instead of silently falling back to
    /// `80` (which would hide a config the server won't start). `None` when the
    /// port is a valid `u16` or unset (unset uses the runtime default, `80`).
    pub port_error: Option<String>,
    /// The configured `ca_root_path`: the PEM root that signs the ACME
    /// **directory's own HTTPS certificate**, needed only for a private CA /
    /// Pebble directory. `None` when unset (the client uses the platform trust
    /// store, which is correct for Let's Encrypt staging and production).
    pub ca_root_path: Option<std::path::PathBuf>,
    /// The rendered invalid `acme.ca_root_path` value when the key is PRESENT
    /// but is not a TOML string (e.g. `ca_root_path = 123` or an array). The
    /// runtime's typed `Option<PathBuf>` deserialization FAILS on such a value
    /// and the server will not boot, so doctor surfaces it rather than silently
    /// treating it as unset — which would report the "no `ca_root_path`
    /// configured" Pass for a config the server rejects. Mirrors the
    /// [`port_error`](Self::port_error) / [`directory_error`](Self::directory_error)
    /// treatment. `None` when the value is a valid string or the key is absent.
    pub ca_root_error: Option<String>,
    /// The rendered offending `domains` entry when the `domains` array contains a
    /// NON-STRING element (e.g. `domains = ["app.example.com", 123]`). The
    /// runtime's typed `Vec<String>` deserialization FAILS on such an entry and
    /// the server won't boot, but doctor previously `filter_map`ped non-strings
    /// away — keeping the valid names and passing while the server rejects the
    /// config. Recorded here so the grader surfaces it as an `acme_config` FAIL.
    /// Also set when `domains` is not a list. `None` when every entry is a
    /// string (or `domains` is absent).
    pub domains_error: Option<String>,
    /// The rendered invalid `acme.renew_before_days` value when the key is
    /// PRESENT but does not deserialize as a `u32` the way the runtime's typed
    /// `AcmeConfig` does (a quoted string like `"30"`, a float, a bool, a
    /// negative, or an out-of-`u32`-range integer). Doctor's old `as_integer()`
    /// chain treated a NON-INTEGER as ABSENT and silently defaulted to 30, so
    /// `doctor --strict` passed a file the runtime refuses to boot on (#1874);
    /// a negative / out-of-range integer did parse, but was clamped to
    /// `u32::MAX` and reported against the `>= 90` renewal-window rule rather
    /// than as the malformed value it is.
    /// Mirrors the [`port_error`](Self::port_error) treatment. `None` when the
    /// value is a valid `u32` or the key is absent (absent uses the runtime
    /// default, 30).
    pub renew_before_days_error: Option<String>,
    /// The rendered `cache_dir` value when it is present but not a string. The
    /// runtime's `PathBuf` field fails to deserialize and the server will not
    /// boot (#2413). `None` when valid or absent.
    pub cache_dir_error: Option<String>,
    /// The rendered `contact_email` value when it is present but not a string
    /// (#2413). `None` when valid or absent.
    pub contact_email_error: Option<String>,
    /// The rendered `acme` value when `[server.tls] acme` is not a table. The
    /// runtime's `Option<AcmeConfig>` fails to deserialize; every other field
    /// holds its default (#2413). `None` when `acme` is a table.
    pub section_error: Option<String>,
    /// The `[server.tls.acme.dns]` section (issue #1620), when configured, as the
    /// runtime's typed `AcmeDnsConfig` sees it. `None` when the section is absent
    /// (HTTP-01 issuance) or when it does not deserialize — see
    /// [`dns_error`](Self::dns_error).
    pub dns: Option<autumn_web::config::AcmeDnsConfig>,
    /// The rendered deserialization error for a PRESENT but malformed
    /// `[server.tls.acme.dns]` section — an unknown provider name, or (most
    /// usefully) an inline `api_token`, which the runtime rejects outright
    /// because DNS credentials never belong in `autumn.toml`. Recorded so the
    /// grader FAILs rather than reporting "no DNS provider configured" for a
    /// config the server refuses to boot on. `None` when the section is valid or
    /// absent.
    pub dns_error: Option<String>,
    /// The `[server.tls.acme.custom_domains]` section (issue #1635), when
    /// configured, as the runtime's typed `CustomDomainsConfig` sees it.
    /// `None` when the section is absent or does not deserialize — see
    /// [`custom_domains_error`](Self::custom_domains_error).
    pub custom_domains: Option<autumn_web::config::CustomDomainsConfig>,
    /// The rendered deserialization error for a PRESENT but malformed
    /// `[server.tls.acme.custom_domains]` section. Recorded so the grader FAILs
    /// rather than reporting "custom domains are off" for a config the server
    /// refuses to boot on. `None` when the section is valid or absent.
    pub custom_domains_error: Option<String>,
}

/// Deserialize `[server.tls.acme] directory` exactly as the runtime does.
///
/// Returns the parsed [`autumn_web::config::AcmeDirectory`], or — on a
/// deserialize error the runtime would fail to boot on (a typo like
/// `directory = "prod"` or a malformed custom table) — the rendered invalid
/// value, so the caller can surface it as an `acme_config` FAIL instead of
/// silently defaulting to staging. An absent `directory` key uses the runtime
/// default (staging).
pub(super) fn parse_acme_directory(
    acme: &toml::Table,
) -> Result<autumn_web::config::AcmeDirectory, String> {
    acme.get("directory").cloned().map_or_else(
        || Ok(autumn_web::config::AcmeDirectory::default()),
        |value| {
            let rendered = value.to_string();
            value
                .try_into::<autumn_web::config::AcmeDirectory>()
                .map_err(|_| rendered.trim().to_owned())
        },
    )
}

/// Deserialize one scalar `[server.tls.acme]` key exactly as the runtime's typed
/// `AcmeConfig` does, keeping the offending value on failure.
///
/// Returns `default` when the key is absent (matching the runtime's `#[serde(default
/// = ...)]`), the deserialized `T` when the value is one the runtime accepts, and
/// otherwise the RENDERED invalid value — so the caller can surface it as an
/// `acme_config` FAIL naming what the operator actually wrote, instead of
/// silently falling back to the default and blessing a config the server refuses
/// to boot on.
pub(super) fn parse_acme_scalar<T: serde::de::DeserializeOwned>(
    acme: &toml::Table,
    key: &str,
    default: T,
) -> Result<T, String> {
    acme.get(key).cloned().map_or_else(
        || Ok(default),
        |value| {
            let rendered = value.to_string();
            value
                .try_into::<T>()
                .map_err(|_| rendered.trim().to_owned())
        },
    )
}

/// Deserialize `[server.tls.acme] http_challenge_port` exactly as the runtime's
/// typed `AcmeConfig` does.
///
/// Returns the parsed `u16`, or — on a value the runtime would fail to
/// deserialize (out of `u16` range like `70000`/`-1`, or a non-integer such as a
/// quoted string) — the rendered invalid value, so the caller can surface it as
/// an `acme_config` FAIL instead of silently falling back to the default `80`.
/// An absent `http_challenge_port` key uses the runtime default (`80`).
pub(super) fn parse_acme_http_challenge_port(acme: &toml::Table) -> Result<u16, String> {
    parse_acme_scalar(acme, "http_challenge_port", 80)
}

/// Deserialize `[server.tls.acme] renew_before_days` exactly as the runtime's
/// typed `AcmeConfig` does.
///
/// Returns the parsed `u32`, or — on a value the runtime would fail to
/// deserialize (negative, out of `u32` range, or a non-integer such as a quoted
/// string, a float, or a bool) — the rendered invalid value, so the caller can
/// surface it as an `acme_config` FAIL instead of silently falling back to the
/// default `30`. An absent `renew_before_days` key uses the runtime default
/// (`30`).
pub(super) fn parse_acme_renew_before_days(acme: &toml::Table) -> Result<u32, String> {
    parse_acme_scalar(acme, "renew_before_days", 30)
}

/// The `FsAcmeStore` subdirectory label for a parsed `acme.directory`.
///
/// Mirrors `autumn_web::acme::directory_label`, replicated here because that
/// helper lives behind the `acme` feature while this doctor path also compiles
/// in the feature-less build. Keep in sync with the store — see
/// `autumn_web::acme::store::FsAcmeStore`, which reads/writes certificates only
/// under `{cache_dir}/{this label}/`.
pub(super) fn acme_directory_label(directory: &autumn_web::config::AcmeDirectory) -> String {
    match directory {
        autumn_web::config::AcmeDirectory::Staging => "staging".to_owned(),
        autumn_web::config::AcmeDirectory::Production => "production".to_owned(),
        // A custom URL is hashed to a short, filesystem-safe token, exactly as
        // `autumn_web::acme::directory_label` / `short_hash` do.
        autumn_web::config::AcmeDirectory::Custom { url } => {
            format!("custom-{}", acme_short_hash(url))
        }
    }
}

/// A short hex digest (first 8 bytes of SHA-256) of `input`.
///
/// Replicates `autumn_web::acme::short_hash` (feature-gated behind `acme`) so
/// the feature-less doctor build derives the same custom-directory label.
pub(super) fn acme_short_hash(input: &str) -> String {
    use sha2::{Digest as _, Sha256};
    let digest = Sha256::digest(input.as_bytes());
    let mut out = String::with_capacity(16);
    for byte in &digest[..8] {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Resolve `[server.tls.acme]` from the parsed `autumn.toml`, if configured.
pub(super) fn resolve_acme_doctor_config(
    toml_table: Option<&toml::Table>,
) -> Option<AcmeDoctorConfig> {
    let acme_value = toml_table?
        .get("server")
        .and_then(toml::Value::as_table)?
        .get("tls")
        .and_then(toml::Value::as_table)?
        .get("acme")?;
    let Some(acme) = acme_value.as_table() else {
        // The runtime cannot deserialize a non-table `acme`; do not skip the checks.
        let empty = toml::Table::new();
        let mut config = resolve_acme_fields(&empty);
        config.section_error = Some(acme_value.to_string().trim().to_owned());
        return Some(config);
    };
    Some(resolve_acme_fields(acme))
}

/// Resolve the keys of a `[server.tls.acme]` table.
pub(super) fn resolve_acme_fields(acme: &toml::Table) -> AcmeDoctorConfig {
    // Record a non-string entry (`domains = ["app.example.com", 123]`) rather than dropping it:
    // the runtime's `Vec<String>` refuses the whole array and does not boot.
    let mut domains = Vec::new();
    let mut domains_error = None;
    match acme.get("domains") {
        None => {}
        Some(toml::Value::Array(array)) => {
            for (index, entry) in array.iter().enumerate() {
                let Some(domain) = entry.as_str() else {
                    domains_error = Some(format!(
                        "entry at index {index} ({}) is not a string",
                        entry.to_string().trim()
                    ));
                    break;
                };
                domains.push(domain.to_owned());
            }
        }
        Some(other) => {
            domains_error = Some(format!("value {} is not a list", other.to_string().trim()));
        }
    }

    let (contact_email, contact_email_error) =
        match parse_acme_scalar(acme, "contact_email", String::new()) {
            Ok(email) => (email, None),
            Err(bad_value) => (String::new(), Some(bad_value)),
        };

    // A valid `u16` is kept as is, including `0`, so the grader fails it as
    // `AcmeConfig::validate()` does. A value serde rejects is recorded, not defaulted.
    let (http_challenge_port, port_error) = match parse_acme_http_challenge_port(acme) {
        Ok(port) => (port, None),
        Err(bad_value) => (80, Some(bad_value)),
    };

    // A valid `u32` is kept as is, including one >= 90, so the grader fails it as
    // `AcmeConfig::validate()` does. A value serde rejects is recorded, not defaulted.
    let (renew_before_days, renew_before_days_error) = match parse_acme_renew_before_days(acme) {
        Ok(days) => (days, None),
        Err(bad_value) => (30, Some(bad_value)),
    };

    let (cache_dir, cache_dir_error) =
        match parse_acme_scalar(acme, "cache_dir", std::path::PathBuf::from("config/acme")) {
            Ok(dir) => (dir, None),
            Err(bad_value) => (std::path::PathBuf::from("config/acme"), Some(bad_value)),
        };

    // A bad `directory` is recorded so the grader fails it; the runtime does not boot on it.
    let (directory_label, directory_error) = match parse_acme_directory(acme) {
        Ok(directory) => (acme_directory_label(&directory), None),
        Err(bad_value) => ("staging".to_owned(), Some(bad_value)),
    };

    // Mirrors the runtime's `Option<PathBuf>`: a non-string value is rejected at boot, so it
    // is recorded as an error rather than read as unset.
    let (ca_root_path, ca_root_error) = match acme.get("ca_root_path") {
        None => (None, None),
        Some(toml::Value::String(path)) => (Some(std::path::PathBuf::from(path)), None),
        Some(other) => (None, Some(other.to_string())),
    };

    // `AcmeDnsConfig` denies unknown fields, so an `api_token = "..."` pasted into
    // `autumn.toml` fails by name instead of sitting ignored in a plaintext file (#1620).
    let (dns, dns_error) =
        acme.get("dns").map_or((None, None), |value| match value
            .clone()
            .try_into::<autumn_web::config::AcmeDnsConfig>(
        ) {
            Ok(dns) => (Some(dns), None),
            Err(e) => (None, Some(e.to_string())),
        });

    // Deserialize `[server.tls.acme.custom_domains]` the same way (#1635). Its
    // `deny_unknown_fields` catches a mistyped key that would otherwise sit in
    // the file doing nothing while every tenant domain stayed pending.
    let (custom_domains, custom_domains_error) =
        acme.get("custom_domains").map_or((None, None), |value| {
            match value
                .clone()
                .try_into::<autumn_web::config::CustomDomainsConfig>()
            {
                Ok(cd) => (Some(cd), None),
                Err(e) => (None, Some(e.to_string())),
            }
        });

    AcmeDoctorConfig {
        domains,
        contact_email,
        http_challenge_port,
        renew_before_days,
        cache_dir,
        directory_label,
        directory_error,
        port_error,
        ca_root_path,
        ca_root_error,
        domains_error,
        renew_before_days_error,
        cache_dir_error,
        contact_email_error,
        section_error: None,
        dns,
        dns_error,
        custom_domains,
        custom_domains_error,
    }
}

/// The shared `acme_config` Fail shape: every ACME-config violation reports the
/// same check name and status, so each rule contributes only a detail + hint.
///
/// Returns the bare [`CheckResult`] rather than a `Some(..)`; the graders that
/// call it return `Option<CheckResult>` (`None` meaning "this rule is satisfied")
/// and wrap it themselves, so the "always Some" is theirs to state, not this
/// constructor's.
pub(super) const fn acme_config_fail(detail: String, hint: &'static str) -> CheckResult {
    CheckResult {
        name: "acme_config",
        status: CheckStatus::Fail,
        detail: Some(detail),
        hint: Some(hint),
    }
}

/// Grade the `[server.tls.acme]` values that the runtime rejects while
/// DESERIALIZING `AcmeConfig` — before `validate()` ever runs.
///
/// Each field here holds the rendered value the operator actually wrote (see
/// [`AcmeDoctorConfig::port_error`] and siblings), recorded because the doctor's
/// own lenient parse would otherwise substitute a default and bless a config the
/// server refuses to boot on. Extracted from [`check_acme_config_impl`] so that
/// grader stays within the line budget, and so this "the runtime cannot even
/// parse this" tier reads as one unit.
pub(super) fn check_acme_deserialize_errors(config: &AcmeDoctorConfig) -> Option<CheckResult> {
    let AcmeDoctorConfig {
        directory_error,
        port_error,
        domains_error,
        renew_before_days_error,
        cache_dir_error,
        contact_email_error,
        section_error,
        ..
    } = config;

    if let Some(bad_value) = section_error {
        return Some(acme_config_fail(
            format!(
                "[server.tls] acme value {bad_value} is not valid: [server.tls.acme] must be a \
                 table. The runtime fails to boot on any other type"
            ),
            "Write [server.tls.acme] as a table with its own keys",
        ));
    }
    if let Some(bad_value) = domains_error {
        return Some(acme_config_fail(
            format!(
                "[server.tls.acme] domains {bad_value}: it must be a list of string hostnames. \
                 The runtime fails to boot on any other type"
            ),
            "List only string hostnames in [server.tls.acme] domains",
        ));
    }
    if let Some(bad_value) = directory_error {
        return Some(acme_config_fail(
            format!(
                "[server.tls.acme] directory value {bad_value} is not a valid ACME directory: use \
                 \"staging\", \"production\", or a custom directory URL. The runtime fails to boot \
                 on this value"
            ),
            "Set [server.tls.acme] directory to \"staging\", \"production\", or a custom directory \
             URL",
        ));
    }
    if let Some(bad_value) = port_error {
        return Some(acme_config_fail(
            format!(
                "[server.tls.acme] http_challenge_port value {bad_value} is not a valid port: it \
                 must be an integer in the range 0-65535 (the runtime fails to boot on an \
                 out-of-range or non-integer value)"
            ),
            "Set [server.tls.acme] http_challenge_port to a valid port number (80, or the port a \
             front-end forwards `:80` to)",
        ));
    }
    if let Some(bad_value) = renew_before_days_error {
        return Some(acme_config_fail(
            format!(
                "[server.tls.acme] renew_before_days value {bad_value} is not a valid renewal \
                 window: it must be a whole number of days in the range 0-4294967295 (the runtime \
                 fails to boot on a negative, out-of-range, or non-integer value such as a quoted \
                 string)"
            ),
            "Set [server.tls.acme] renew_before_days to a whole number of days below 90 (default \
             30), unquoted",
        ));
    }
    if let Some(bad_value) = cache_dir_error {
        return Some(acme_config_fail(
            format!(
                "[server.tls.acme] cache_dir value {bad_value} is not a valid path: it must be \
                 a string. The runtime fails to boot on any other type"
            ),
            "Set [server.tls.acme] cache_dir to a quoted directory path",
        ));
    }
    if let Some(bad_value) = contact_email_error {
        return Some(acme_config_fail(
            format!(
                "[server.tls.acme] contact_email value {bad_value} is not valid: it must be a \
                 string. The runtime fails to boot on any other type"
            ),
            "Set [server.tls.acme] contact_email to a quoted email address",
        ));
    }
    None
}

/// Grade the resolved ACME config against the runtime's boot-time invariants,
/// mirroring [`autumn_web::config::AcmeConfig::validate`] (pure; injectable for
/// tests).
///
/// The runtime `TlsConfig::validate()` / `AcmeConfig::validate()` REJECTS an ACME
/// config that (a) has a `directory` value that fails to deserialize as
/// [`autumn_web::config::AcmeDirectory`], (b) lists no `domains`, (c) has a blank
/// `contact_email`, (d) includes a wildcard domain with no
/// `[server.tls.acme.dns]` section (or a malformed one), or (e) has a
/// `[server.tls.acme.dns]` section its own `validate()` rejects — the server
/// exits at boot in every case. `validate()`'s fifth
/// rule, a blank `ca_root_path`, is graded by
/// [`check_acme_ca_root_impl`] instead: the whole `ca_root_path` story (blank,
/// non-string, unreadable, unusable, a bundle, or redundant against a public
/// directory) belongs in one check with one name, rather than splitting the
/// blank case away from its siblings. Doctor previously turned
/// a missing/empty `domains` into an empty list and reported `acme_stored_cert`
/// as Pass with no probes, and silently defaulted a malformed `directory` to
/// staging, so `doctor --strict` blessed a deployment that immediately exits.
/// This grader returns a `Fail` [`CheckResult`] for the first violated rule
/// (messages mirror the runtime's), or `None` when the ACME config is valid.
///
/// The recorded deserialize errors on `config` — [`section_error`],
/// [`domains_error`], [`directory_error`], [`port_error`],
/// [`renew_before_days_error`], [`cache_dir_error`] and [`contact_email_error`] —
/// are checked FIRST, because the runtime DESERIALIZES `AcmeConfig` (failing on a
/// non-table `acme`, a non-list or non-string `domains`, a bad `directory`, a
/// non-string `cache_dir` / `contact_email`, or an out-of-range / non-integer
/// `http_challenge_port` / `renew_before_days`) before it ever runs
/// `validate()`. Each one is a rendered invalid value the operator wrote, so the
/// FAIL can name it.
///
/// [`section_error`]: AcmeDoctorConfig::section_error
/// [`cache_dir_error`]: AcmeDoctorConfig::cache_dir_error
/// [`contact_email_error`]: AcmeDoctorConfig::contact_email_error
/// [`domains_error`]: AcmeDoctorConfig::domains_error
/// [`directory_error`]: AcmeDoctorConfig::directory_error
/// [`port_error`]: AcmeDoctorConfig::port_error
/// [`renew_before_days_error`]: AcmeDoctorConfig::renew_before_days_error
#[must_use]
pub fn check_acme_config_impl(config: &AcmeDoctorConfig) -> Option<CheckResult> {
    let AcmeDoctorConfig {
        domains,
        contact_email,
        http_challenge_port,
        renew_before_days,
        ..
    } = config;

    // The runtime deserializes `AcmeConfig` before it validates it, so a value it
    // cannot even parse is graded first.
    if let Some(deserialize_fail) = check_acme_deserialize_errors(config) {
        return Some(deserialize_fail);
    }

    if domains.is_empty() {
        return Some(acme_config_fail(
            "[server.tls.acme] domains must list at least one domain to request a certificate for"
                .to_owned(),
            "Add at least one domain to [server.tls.acme] domains",
        ));
    }
    if contact_email.trim().is_empty() {
        return Some(acme_config_fail(
            "[server.tls.acme] contact_email must be set (the ACME CA requires an account contact \
             for expiry notifications)"
                .to_owned(),
            "Set [server.tls.acme] contact_email",
        ));
    }
    if *http_challenge_port == 0 {
        return Some(acme_config_fail(
            "[server.tls.acme] http_challenge_port must not be 0: port 0 binds an ephemeral \
             OS-assigned port that the ACME HTTP-01 validator (which always connects on port 80) \
             can never reach, so every issuance fails. Use 80, or the port a front-end forwards \
             `:80` to"
                .to_owned(),
            "Set [server.tls.acme] http_challenge_port to 80 (or the port `:80` forwards to)",
        ));
    }
    if *renew_before_days >= 90 {
        return Some(acme_config_fail(
            format!(
                "[server.tls.acme] renew_before_days ({renew_before_days}) must be less than 90: \
                 it is compared against the issued certificate's remaining validity, and \
                 publicly-trusted CAs (e.g. Let's Encrypt) issue certificates that live at most \
                 ~90 days. A value >= the certificate lifetime keeps the cert perpetually inside \
                 its renew-before window, so the renewal loop would order a fresh certificate \
                 every hour and burn the CA's rate limits"
            ),
            "Set [server.tls.acme] renew_before_days below 90 (default 30)",
        ));
    }
    if let Some(fail) = check_acme_domain_entries(domains, config.dns.is_some()) {
        return Some(fail);
    }
    // Mirror `AcmeDnsConfig::validate()` too: a DNS section the runtime rejects
    // (an exec provider with no command, a zero propagation budget, an
    // unparseable resolver) exits at boot exactly like a bad `domains` entry.
    config.dns.as_ref().and_then(|dns| {
        dns.validate().err().map(|message| {
            acme_config_fail(
                message,
                "Fix the [server.tls.acme.dns] section; the server refuses to boot on it",
            )
        })
    })
}

/// Grade individual `[server.tls.acme] domains` entries (blank / wildcard /
/// padded), mirroring `AcmeConfig::validate`'s per-entry rules. Extracted from
/// [`check_acme_config_impl`] to keep that grader within the line budget.
///
/// `dns_configured` is whether `[server.tls.acme.dns]` is present: since #1620 a
/// wildcard is valid exactly when it is, because only DNS-01 can validate a
/// wildcard identifier.
pub(super) fn check_acme_domain_entries(
    domains: &[String],
    dns_configured: bool,
) -> Option<CheckResult> {
    for (index, domain) in domains.iter().enumerate() {
        let trimmed = domain.trim();
        if trimmed.is_empty() {
            return Some(acme_config_fail(
                format!(
                    "[server.tls.acme] domains must not contain blank entries (entry at index \
                     {index} is empty or whitespace-only)"
                ),
                "Remove blank/whitespace-only entries from [server.tls.acme] domains",
            ));
        }
        if trimmed.contains('*') {
            if !dns_configured {
                return Some(acme_config_fail(
                    format!(
                        "[server.tls.acme] wildcard domain `{trimmed}` needs the DNS-01 \
                         challenge: an ACME CA will not validate a wildcard identifier over \
                         HTTP-01. Add a [server.tls.acme.dns] section naming your DNS provider \
                         (and the credentials-store key holding its API token), or list explicit \
                         hostnames instead"
                    ),
                    "Add a [server.tls.acme.dns] section, or list explicit hostnames",
                ));
            }
            let Some(base) = trimmed.strip_prefix("*.") else {
                return Some(acme_config_fail(
                    format!(
                        "[server.tls.acme] domain `{trimmed}` is not a usable wildcard: a \
                         wildcard SAN must be written as `*.` followed by the base domain (e.g. \
                         `*.myapp.com`) — a `*` anywhere else is not matched by any client"
                    ),
                    "Write the wildcard as `*.<base domain>`",
                ));
            };
            if base.is_empty() || base.contains('*') {
                return Some(acme_config_fail(
                    format!(
                        "[server.tls.acme] domain `{trimmed}` is not a usable wildcard: exactly \
                         one leading `*.` is allowed and the base domain after it must be \
                         non-empty (e.g. `*.myapp.com`)"
                    ),
                    "Write the wildcard as `*.<base domain>`, with exactly one leading `*.`",
                ));
            }
        }
        // The runtime uses the entry untrimmed as the SAN and the order's DNS identifier, so
        // `AcmeConfig::validate()` rejects a padded entry.
        if domain != trimmed {
            return Some(acme_config_fail(
                format!(
                    "[server.tls.acme] domain `{domain}` (entry at index {index}) has leading or \
                     trailing whitespace: the entry is used verbatim as the certificate's SAN and \
                     as the ACME order's DNS identifier, so the padded value would be requested \
                     as-is. Write it as `{trimmed}`"
                ),
                "Remove the leading/trailing whitespace from the [server.tls.acme] domains entry",
            ));
        }
    }
    None
}

/// The base domains the `--online` doctor probes for `_acme-challenge` DNS.
///
/// Issuance orders an authorization for each name, so all configured domains
/// are probed. A `*.` entry maps to its base domain, which holds the challenge
/// record. A duplicate of an explicit apex is dropped (#1620). Port and address
/// checks use [`acme_online_reachability_hosts`].
pub(super) fn acme_online_probe_domains(config: &AcmeDoctorConfig) -> Vec<String> {
    let mut probed: Vec<String> = Vec::new();
    for domain in &config.domains {
        let target = domain.strip_prefix("*.").unwrap_or(domain).to_owned();
        if !target.is_empty() && !probed.contains(&target) {
            probed.push(target);
        }
    }
    probed
}

/// The label that stands in for a wildcard in reachability probes.
pub(super) const WILDCARD_PROBE_LABEL: &str = "doctor-check";

/// The hosts the `--online` doctor probes for address and port reachability.
///
/// A wildcard often has no apex record. Probing the base domain would warn
/// although the covered hosts resolve. So a `*.` entry is probed as a host it
/// covers (#2478). The `_acme-challenge` check keeps the base name. See
/// [`acme_online_probe_domains`].
pub(super) fn acme_online_reachability_hosts(config: &AcmeDoctorConfig) -> Vec<String> {
    let mut hosts: Vec<String> = Vec::new();
    for domain in &config.domains {
        let host = match domain.strip_prefix("*.") {
            Some("") => continue,
            Some(base) => format!("{WILDCARD_PROBE_LABEL}.{base}"),
            None => domain.clone(),
        };
        if !host.is_empty() && !hosts.contains(&host) {
            hosts.push(host);
        }
    }
    hosts
}

/// Inspect the stored ACME certificate for the CONFIGURED domains under the
/// configured directory namespace and grade its expiry, offline (reuses the
/// #1603 `inspect_leaf` path). `cache_dir` + `directory_label` are the same
/// pair `FsAcmeStore` is constructed from; `domains` is the active
/// `acme.domains`. Returns [`TlsDoctorData::NotConfigured`] when no cert for
/// the configured domains is stored yet (a first run before issuance is not a
/// failure).
pub(super) fn resolve_acme_stored_cert_data(
    cache_dir: &std::path::Path,
    directory_label: &str,
    domains: &[String],
) -> TlsDoctorData {
    // Inspect EXACTLY the cert the runtime loads for these domains
    // (`CertId::from_domains(domains)`), not whichever file is newest.
    let Some((chain, key)) = configured_acme_cert_pair(cache_dir, directory_label, domains) else {
        return TlsDoctorData::NotConfigured;
    };

    #[cfg(feature = "tls")]
    {
        let now = i64::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs()),
        )
        .unwrap_or(i64::MAX);
        match autumn_web::tls::inspect_leaf(&chain, &key, now) {
            Ok(inspection) => TlsDoctorData::Healthy {
                not_yet_valid: inspection.is_not_yet_valid(now),
                expired: inspection.is_expired(now),
                days_until_expiry: inspection.days_until_expiry(now),
            },
            Err(e) => TlsDoctorData::Invalid {
                detail: e.to_string(),
            },
        }
    }
    #[cfg(not(feature = "tls"))]
    {
        let _ = (chain, key);
        TlsDoctorData::FeatureDisabled
    }
}

/// Locate the stored chain+key pair for the CONFIGURED domains under
/// `{cache_dir}/{directory_label}/` — the same directory namespace the
/// runtime's `FsAcmeStore` loads from. Inspecting the cert id derived from
/// the ACTIVE `acme.domains` (rather than whichever file is newest) matches
/// what `build_acme_tls_listener` loads: if `domains` changed and old cert
/// files remain, an expired-but-ignored old cert must not fail `--strict`,
/// and a healthy old cert for other domains must not be reported as the
/// stored cert for these domains. Returns `None` (→ "no cert yet for the
/// configured domains", a benign first-run state) when either half is
/// absent.
///
/// This crate's `tls` feature — on by default — pulls in `autumn-web/acme`
/// (see `tls = [...]` in `Cargo.toml`); this crate's OWN, separate `acme`
/// feature flag is not in `default` and is not what gates
/// `autumn_web::acme`'s availability, so `tls` is the cfg to key off here.
/// When it's enabled, this reuses `FsAcmeStore::find_cert_for_domains`
/// directly (issue #1864) rather than re-deriving the on-disk layout, so
/// doctor and the runtime store can never drift apart on where a certificate
/// lives. The feature-less fallback below re-derives the same layout by
/// hand, since it cannot name the feature-gated `FsAcmeStore` type at all.
#[cfg(feature = "tls")]
pub(super) fn configured_acme_cert_pair(
    cache_dir: &std::path::Path,
    directory_label: &str,
    domains: &[String],
) -> Option<(std::path::PathBuf, std::path::PathBuf)> {
    autumn_web::acme::store::FsAcmeStore::new(cache_dir, directory_label)
        .find_cert_for_domains(domains)
}

/// Feature-less fallback: replicates `FsAcmeStore::find_cert_for_domains`'s
/// on-disk layout and `CertId::from_domains`'s hashing by hand, because
/// `autumn_web::acme` is not compiled in without this crate's `tls` feature
/// (see the sibling `#[cfg(feature = "tls")]` implementation above). Keep in
/// EXACT sync with `store.rs` — a `#[cfg(feature = "tls")]` test
/// (`doctor_cert_id_matches_store`) asserts `acme_cert_id` stays byte-for-byte
/// equal to `CertId::from_domains`.
#[cfg(not(feature = "tls"))]
pub(super) fn configured_acme_cert_pair(
    cache_dir: &std::path::Path,
    directory_label: &str,
    domains: &[String],
) -> Option<(std::path::PathBuf, std::path::PathBuf)> {
    let cert_dir = cache_dir.join(directory_label);
    let id = acme_cert_id(domains);
    let chain = cert_dir.join(format!("{id}.chain.pem"));
    let key = cert_dir.join(format!("{id}.key.pem"));
    if chain.exists() && key.exists() {
        Some((chain, key))
    } else {
        None
    }
}

/// The stable certificate id for a domain set, replicating
/// `autumn_web::acme::store::CertId::from_domains`. Only compiled for the
/// feature-less fallback above (or under test, where the drift-guard
/// comparison needs it too even when `tls` is enabled): sort + dedup the
/// domains, SHA-256 each with a trailing NUL separator, and hex-encode the
/// first 16 digest bytes.
#[cfg(any(not(feature = "tls"), test))]
pub(super) fn acme_cert_id(domains: &[String]) -> String {
    use sha2::{Digest as _, Sha256};
    let mut sorted: Vec<&str> = domains.iter().map(String::as_str).collect();
    sorted.sort_unstable();
    sorted.dedup();
    let mut hasher = Sha256::new();
    for domain in sorted {
        hasher.update(domain.as_bytes());
        hasher.update(b"\0");
    }
    let digest = hasher.finalize();
    let mut out = String::with_capacity(32);
    for byte in &digest[..16] {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// The largest `ca_root_path` file doctor will parse. A root PEM is a couple of
/// kilobytes; anything past this is not one, and reading it unbounded (a FIFO,
/// `/dev/zero`, a stray archive) would hang or balloon the CLI.
pub(super) const MAX_CA_ROOT_BYTES: u64 = 1 << 20;

/// What `autumn doctor` observed about the configured ACME `ca_root_path`.
///
/// A dedicated type (rather than a bare `Result`) so the grader stays pure and
/// every outcome is unit-testable without touching the filesystem.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AcmeCaRootData {
    /// No `ca_root_path` configured — the ACME client uses the platform's trust
    /// store, which is what Let's Encrypt needs.
    NotConfigured,
    /// No `ca_root_path` configured, but the directory is a CUSTOM one whose
    /// root the platform trust store probably does not carry.
    MissingForPrivateDirectory,
    /// The key is present but is not a TOML string, so the runtime's
    /// `Option<PathBuf>` deserialization rejects it and the server will not boot.
    Malformed {
        /// The rendered offending value.
        value: String,
    },
    /// The key is present but blank, which `AcmeConfig::validate()` rejects at
    /// boot.
    Blank,
    /// The file parses and its first certificate is a usable trust anchor.
    Usable,
    /// Usable, but the file holds more than one certificate and only the
    /// **first** is installed as a trust anchor.
    ExtraCertificatesIgnored {
        /// The configured path, for the message.
        path: String,
        /// How many certificates the file holds.
        certificates: usize,
    },
    /// Configured alongside a built-in Let's Encrypt directory, whose API
    /// endpoint is publicly trusted — so this can only ever narrow trust and
    /// break issuance.
    UnneededForPublicDirectory {
        /// The configured path, for the message.
        path: String,
        /// The configured built-in directory (`staging` / `production`).
        directory: String,
    },
    /// The path does not exist, is not a regular file, is too large to be a
    /// root PEM, or could not be opened.
    Unreadable {
        /// The configured path, for the message.
        path: String,
        /// Why it could not be used.
        reason: String,
    },
    /// The file was read but yields no usable trust anchor.
    NotACertificate {
        /// The configured path, for the message.
        path: String,
        /// Why the content is unusable.
        reason: String,
    },
}

/// Grade the ACME `ca_root_path` (pure; injectable for tests).
///
/// The ACME client speaks HTTPS to the directory. When `ca_root_path` is set it
/// replaces the client's trust anchors wholesale, so an unreadable or non-PEM
/// file is not a warning: **every** order fails at the TLS handshake, before a
/// single authorization is created, and the app serves nothing but the
/// self-signed placeholder. That is a Fail, caught here rather than in
/// production.
/// Grade the `ca_root_path` outcomes that CANNOT work until the operator
/// changes something — a value the server refuses to boot on, or a file that
/// yields no usable trust anchor. Split out of
/// [`check_acme_ca_root_impl`] to keep both functions readable; the seam is
/// "can this configuration ever succeed as written?".
pub(super) fn check_acme_ca_root_failure(data: &AcmeCaRootData) -> CheckResult {
    match data {
        AcmeCaRootData::Malformed { value } => CheckResult {
            name: "acme_ca_root",
            status: CheckStatus::Fail,
            detail: Some(format!(
                "[server.tls.acme] ca_root_path is {value}, not a string; the server will not \
                 start with this value"
            )),
            hint: Some("Set ca_root_path to a quoted path, e.g. \"config/ca-root.pem\""),
        },
        AcmeCaRootData::Blank => CheckResult {
            name: "acme_ca_root",
            status: CheckStatus::Fail,
            detail: Some(
                "[server.tls.acme] ca_root_path is set but blank; the server refuses to start \
                 with it"
                    .into(),
            ),
            hint: Some(
                "Remove ca_root_path to use the platform trust store, or point it at the PEM \
                 root that signs your ACME directory's HTTPS certificate",
            ),
        },
        AcmeCaRootData::Unreadable { path, reason } => CheckResult {
            name: "acme_ca_root",
            status: CheckStatus::Fail,
            detail: Some(format!(
                "[server.tls.acme] ca_root_path {path} cannot be read ({reason}); the ACME \
                 client would trust no roots at all and every order would fail its TLS handshake"
            )),
            hint: Some(
                "Point ca_root_path at the PEM root that signs your ACME directory's HTTPS \
                 certificate, or remove it to use the platform trust store",
            ),
        },
        AcmeCaRootData::NotACertificate { path, reason } => CheckResult {
            name: "acme_ca_root",
            status: CheckStatus::Fail,
            detail: Some(format!(
                "[server.tls.acme] ca_root_path {path} yields no usable trust anchor ({reason})"
            )),
            hint: Some(
                "ca_root_path must be a PEM file whose first section is the ACME directory's \
                 root certificate (a `-----BEGIN CERTIFICATE-----` block)",
            ),
        },
        // The advisory outcomes are graded by the caller.
        AcmeCaRootData::NotConfigured
        | AcmeCaRootData::MissingForPrivateDirectory
        | AcmeCaRootData::Usable
        | AcmeCaRootData::ExtraCertificatesIgnored { .. }
        | AcmeCaRootData::UnneededForPublicDirectory { .. } => {
            unreachable!("advisory ca_root_path outcomes are graded by check_acme_ca_root_impl")
        }
    }
}

#[must_use]
pub fn check_acme_ca_root_impl(data: &AcmeCaRootData) -> CheckResult {
    match data {
        AcmeCaRootData::NotConfigured => CheckResult {
            name: "acme_ca_root",
            status: CheckStatus::Pass,
            detail: Some(
                "no ca_root_path configured; the ACME client uses the platform trust store \
                 (correct for Let's Encrypt staging and production)"
                    .into(),
            ),
            hint: None,
        },
        AcmeCaRootData::MissingForPrivateDirectory => CheckResult {
            name: "acme_ca_root",
            status: CheckStatus::Warn,
            detail: Some(
                "[server.tls.acme] sets a custom directory but no ca_root_path, so the ACME \
                 client falls back to the platform trust store; unless that directory's root is \
                 installed host-wide, the TLS handshake to it fails and every order dies before \
                 an authorization is created"
                    .into(),
            ),
            hint: Some(
                "Point ca_root_path at the PEM root that signs your ACME directory's HTTPS \
                 certificate, or install it in the host trust store",
            ),
        },
        AcmeCaRootData::Usable => CheckResult {
            name: "acme_ca_root",
            status: CheckStatus::Pass,
            detail: Some("ca_root_path holds a usable trust anchor for the ACME directory".into()),
            hint: None,
        },
        AcmeCaRootData::ExtraCertificatesIgnored { path, certificates } => CheckResult {
            name: "acme_ca_root",
            status: CheckStatus::Warn,
            detail: Some(format!(
                "[server.tls.acme] ca_root_path {path} holds {certificates} certificates, but \
                 only the FIRST is installed as a trust anchor; if the root is not first, every \
                 ACME order will fail its TLS handshake"
            )),
            hint: Some(
                "Point ca_root_path at a file containing just the ACME directory's root \
                 certificate, not a leaf/intermediate bundle",
            ),
        },
        AcmeCaRootData::UnneededForPublicDirectory { path, directory } => CheckResult {
            name: "acme_ca_root",
            status: CheckStatus::Warn,
            detail: Some(format!(
                "[server.tls.acme] ca_root_path {path} is set with directory = \"{directory}\"; \
                 Let's Encrypt's API endpoint is publicly trusted, and this replaces the \
                 platform trust store with just that root, so orders will fail unless it \
                 happens to sign Let's Encrypt's endpoint"
            )),
            hint: Some(
                "Remove ca_root_path for a Let's Encrypt directory; it is only for a private CA \
                 or a Pebble test server reached via a custom directory",
            ),
        },
        failure => check_acme_ca_root_failure(failure),
    }
}

/// Whether `directory_label` names a custom (non-Let's Encrypt) ACME directory.
///
/// `acme_directory_label` renders the built-ins as `staging` / `production` and
/// every custom URL as `custom-{hash}`, so anything else is custom by
/// construction. Kept as one predicate because two branches of
/// [`resolve_acme_ca_root_data`] depend on the same distinction and must not
/// drift apart.
pub(super) fn is_custom_directory(directory_label: &str) -> bool {
    !matches!(directory_label, "staging" | "production")
}

/// Read and validate the configured `ca_root_path` into an [`AcmeCaRootData`].
///
/// Deliberately parses with the SAME code path
/// `instant_acme::Account::builder_with_root` uses — `CertificateDer::from_pem_file`
/// (which decodes only the **first** PEM section) followed by
/// `RootCertStore::add` — so doctor cannot pass a file the runtime then rejects,
/// nor bless a bundle whose root is not first.
pub(super) fn resolve_acme_ca_root_data(
    path: Option<&std::path::Path>,
    ca_root_error: Option<&str>,
    directory_label: &str,
) -> AcmeCaRootData {
    use rustls::pki_types::CertificateDer;
    use rustls::pki_types::pem::PemObject as _;

    if let Some(value) = ca_root_error {
        return AcmeCaRootData::Malformed {
            value: value.to_owned(),
        };
    }
    let Some(path) = path else {
        // A custom directory's root is rarely in the platform store, so every order would fail
        // its handshake. Warn, not fail: the root may be installed host-wide, which doctor
        // cannot see.
        return if is_custom_directory(directory_label) {
            AcmeCaRootData::MissingForPrivateDirectory
        } else {
            AcmeCaRootData::NotConfigured
        };
    };
    // `AcmeConfig::validate()` rejects a blank path at boot.
    if path.to_str().is_none_or(|p| p.trim().is_empty()) {
        return AcmeCaRootData::Blank;
    }
    let rendered = path.display().to_string();

    // Bound the read before touching the contents: a FIFO or a device node would
    // otherwise stall the CLI, and every other doctor probe is bounded.
    match std::fs::metadata(path) {
        Err(e) => {
            return AcmeCaRootData::Unreadable {
                path: rendered,
                reason: e.to_string(),
            };
        }
        Ok(meta) if !meta.is_file() => {
            return AcmeCaRootData::Unreadable {
                path: rendered,
                reason: "not a regular file".to_owned(),
            };
        }
        Ok(meta) if meta.len() > MAX_CA_ROOT_BYTES => {
            return AcmeCaRootData::Unreadable {
                path: rendered,
                reason: format!("{} bytes is far larger than a root PEM", meta.len()),
            };
        }
        Ok(_) => {}
    }

    let first = match CertificateDer::from_pem_file(path) {
        Ok(der) => der,
        Err(e) => {
            return AcmeCaRootData::NotACertificate {
                path: rendered,
                reason: e.to_string(),
            };
        }
    };
    // `builder_with_root` installs it via `RootCertStore::add`, which parses the
    // DER; a PEM block holding junk gets past the decoder but not past this.
    let mut roots = rustls::RootCertStore::empty();
    if let Err(e) = roots.add(first) {
        return AcmeCaRootData::NotACertificate {
            path: rendered,
            reason: e.to_string(),
        };
    }

    // A pinned root against a publicly trusted Let's Encrypt endpoint can only break issuance.
    // Graded before the bundle case: the fix is to remove `ca_root_path`, not to trim the bundle.
    if !is_custom_directory(directory_label) {
        return AcmeCaRootData::UnneededForPublicDirectory {
            path: rendered,
            directory: directory_label.to_owned(),
        };
    }

    // Only the first section is ever installed, so warn when the operator has
    // handed us a bundle: the root is conventionally LAST in one.
    let certificates = CertificateDer::pem_file_iter(path).map_or(1, |iter| iter.flatten().count());
    if certificates > 1 {
        return AcmeCaRootData::ExtraCertificatesIgnored {
            path: rendered,
            certificates,
        };
    }

    AcmeCaRootData::Usable
}

/// Grade the stored ACME certificate's expiry (pure; injectable for tests).
///
/// Mirrors [`check_tls_impl`] but names the check `acme_stored_cert` and reads
/// "no stored certificate yet" (`NotConfigured`) as a benign Pass — the renewal
/// task will issue one on first boot.
///
/// [`check_tls_impl`]: super::config_checks::check_tls_impl
#[must_use]
pub fn check_acme_stored_cert_impl(data: &TlsDoctorData) -> CheckResult {
    match data {
        TlsDoctorData::NotConfigured => CheckResult {
            name: "acme_stored_cert",
            status: CheckStatus::Pass,
            detail: Some("no ACME certificate stored yet; it will be issued on first boot".into()),
            hint: None,
        },
        TlsDoctorData::FeatureDisabled => CheckResult {
            name: "acme_stored_cert",
            status: CheckStatus::Warn,
            detail: Some(
                "[server.tls.acme] is configured but this autumn CLI was built without the `tls` \
                 feature, so the stored certificate could not be inspected"
                    .into(),
            ),
            hint: Some("Rebuild the autumn CLI with the `tls` feature to enable TLS diagnostics"),
        },
        TlsDoctorData::Invalid { detail } => CheckResult {
            name: "acme_stored_cert",
            status: CheckStatus::Fail,
            detail: Some(detail.clone()),
            hint: Some("Delete the corrupt cert from the ACME cache_dir so it is re-issued"),
        },
        TlsDoctorData::Healthy {
            not_yet_valid: true,
            ..
        } => CheckResult {
            name: "acme_stored_cert",
            status: CheckStatus::Fail,
            detail: Some(
                "the stored ACME certificate is not yet valid (its notBefore is in the future)"
                    .into(),
            ),
            hint: Some("Check the renewal task logs; renewal should have replaced it"),
        },
        TlsDoctorData::Healthy {
            expired: true,
            days_until_expiry,
            ..
        } => CheckResult {
            name: "acme_stored_cert",
            status: CheckStatus::Fail,
            detail: Some(format!(
                "the stored ACME certificate expired {} day(s) ago",
                days_until_expiry.abs()
            )),
            hint: Some("Check the renewal task logs; renewal should have replaced it"),
        },
        TlsDoctorData::Healthy {
            expired: false,
            days_until_expiry,
            ..
        } if *days_until_expiry <= 30 => CheckResult {
            name: "acme_stored_cert",
            status: CheckStatus::Warn,
            detail: Some(format!(
                "the stored ACME certificate expires in {days_until_expiry} day(s)"
            )),
            hint: Some("The renewal task should renew it automatically; watch for renewal errors"),
        },
        TlsDoctorData::Healthy {
            days_until_expiry, ..
        } => CheckResult {
            name: "acme_stored_cert",
            status: CheckStatus::Pass,
            detail: Some(format!(
                "stored ACME certificate valid ({days_until_expiry} day(s) until expiry)"
            )),
            hint: None,
        },
    }
}
