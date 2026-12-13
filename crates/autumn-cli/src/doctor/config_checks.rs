//! Deprecated keys, signing secret, rate limit, proxy, trusted host and TLS checks.

use super::types::{CheckResult, CheckStatus, DoctorDeprecation};
use super::{SIGNING_SECRET_DEMO_VALUES, SIGNING_SECRET_MIN_LEN};

/// Check for deprecated config key usage (pure, injectable for tests).
///
/// Emits one `⚠️ deprecated_keys` check with one line of `detail` per offending
/// key, consistent with how `check_toml_content` aggregates unknown-key errors.
pub fn check_deprecated_keys_impl(found: &[DoctorDeprecation]) -> CheckResult {
    if found.is_empty() {
        return CheckResult {
            name: "deprecated_keys",
            status: CheckStatus::Pass,
            detail: Some("no deprecated configuration keys in use".into()),
            hint: None,
        };
    }

    let lines: Vec<String> = found
        .iter()
        .map(|d| {
            let repl = d
                .replacement
                .as_deref()
                .unwrap_or("remove it (no replacement)");
            format!(
                "{} is deprecated since {} (use {}; removed in {})",
                d.path, d.since, repl, d.remove_in
            )
        })
        .collect();

    CheckResult {
        name: "deprecated_keys",
        status: CheckStatus::Warn,
        detail: Some(lines.join("\n")),
        hint: Some(
            "Migrate to the replacement keys before the removal version; \
             deprecated keys are still honored during the deprecation window",
        ),
    }
}

/// Check signing-secret readiness (pure, injectable for tests).
///
/// - **Dev/test** (`is_production = false`): warns when no secret is configured
///   — sessions and CSRF tokens ride unsigned, and local-storage signed URLs
///   use an ephemeral per-process key — and passes when a secret is set.
/// - **Production** (`is_production = true`): fails when the secret is missing,
///   below the minimum entropy floor, or matches a known demo/template value.
pub fn check_signing_secret_impl(secret: Option<&str>, is_production: bool) -> CheckResult {
    match secret {
        None if is_production => CheckResult {
            name: "signing_secret",
            status: CheckStatus::Fail,
            detail: Some("no signing secret configured in production".into()),
            hint: Some(
                "Set AUTUMN_SECURITY__SIGNING_SECRET (generate with `openssl rand -hex 32`)",
            ),
        },
        None => CheckResult {
            name: "signing_secret",
            status: CheckStatus::Warn,
            detail: Some(
                "no signing secret configured (dev/test only): sessions and \
                 CSRF tokens ride unsigned; local-storage signed URLs use an \
                 ephemeral per-process key instead"
                    .into(),
            ),
            hint: Some("Set AUTUMN_SECURITY__SIGNING_SECRET before deploying to production"),
        },
        Some(s) if is_production => {
            // Demo-value check first: "changeme" is more informative than "too short".
            let lower = s.to_ascii_lowercase();
            if SIGNING_SECRET_DEMO_VALUES.iter().any(|&d| lower == d) {
                return CheckResult {
                    name: "signing_secret",
                    status: CheckStatus::Fail,
                    detail: Some("signing secret matches a known demo/template value".into()),
                    hint: Some("Generate a new secret: `openssl rand -hex 32`"),
                };
            }
            let byte_len = s.len();
            if byte_len < SIGNING_SECRET_MIN_LEN {
                return CheckResult {
                    name: "signing_secret",
                    status: CheckStatus::Fail,
                    detail: Some(format!(
                        "signing secret too short: {byte_len} bytes \
                         (minimum {SIGNING_SECRET_MIN_LEN})"
                    )),
                    hint: Some("Generate a longer secret: `openssl rand -hex 32`"),
                };
            }
            CheckResult {
                name: "signing_secret",
                status: CheckStatus::Pass,
                detail: Some("signing secret is present and meets entropy requirements".into()),
                hint: None,
            }
        }
        Some(_) => CheckResult {
            name: "signing_secret",
            status: CheckStatus::Pass,
            detail: Some("signing secret is configured".into()),
            hint: None,
        },
    }
}

/// Check that the rate-limit key strategy is consistent with mounted auth middleware.
///
/// When `key_strategy = "authenticated_principal"`, the rate limiter reads a
/// `RateLimitPrincipal` extension that must be set by the auth layer. If no
/// auth extractor is mounted, unauthenticated requests still fall back to IP
/// keying, but authenticated routes will never use the principal bucket.
///
/// `auth_extractor_mounted` should be `true` when the project has auth configured
/// (e.g. `[auth]` section present and enabled in `autumn.toml`).
///
/// In strict mode (`autumn doctor --strict`), a warning is surfaced as an error.
pub fn check_rate_limit_key_strategy_impl(
    key_strategy: &str,
    auth_extractor_mounted: bool,
) -> CheckResult {
    if !key_strategy.is_empty()
        && key_strategy != "ip"
        && key_strategy != "api_token"
        && key_strategy != "authenticated_principal"
    {
        return CheckResult {
            name: "rate_limit_key_strategy",
            status: CheckStatus::Fail,
            detail: Some(format!(
                "rate_limit.key_strategy = {key_strategy:?} is not a valid strategy"
            )),
            hint: Some("Expected \"ip\", \"api_token\", or \"authenticated_principal\""),
        };
    }

    if key_strategy == "authenticated_principal" && !auth_extractor_mounted {
        return CheckResult {
            name: "rate_limit_key_strategy",
            status: CheckStatus::Warn,
            detail: Some(
                "rate_limit.key_strategy = \"authenticated_principal\" is configured \
                 but no auth extractor is mounted — unauthenticated requests will \
                 always fall back to IP keying, so the per-principal budget \
                 is never applied to authenticated callers"
                    .into(),
            ),
            hint: Some(
                "Mount an auth layer (e.g. `[auth]` in autumn.toml) or change \
                 key_strategy to \"ip\" or \"api_token\"",
            ),
        };
    }

    CheckResult {
        name: "rate_limit_key_strategy",
        status: CheckStatus::Pass,
        detail: Some(format!(
            "rate_limit.key_strategy = {:?} is compatible with the current auth configuration",
            if key_strategy.is_empty() {
                "ip"
            } else {
                key_strategy
            }
        )),
        hint: None,
    }
}

/// Input data for the proxy-conflict check, resolved from `autumn.toml` and env vars.
#[derive(Default)]
pub struct ProxyConflictData {
    pub new_ranges: Vec<String>,
    pub new_trust_fwd: bool,
    pub new_hops: Option<u32>,
    pub old_ranges: Vec<String>,
    pub old_trust_fwd: bool,
}

/// Warn when both `[security.trusted_proxies]` and the deprecated
/// `[security.rate_limit]` proxy fields are configured with conflicting values.
pub fn check_proxy_conflict_impl(data: &ProxyConflictData) -> CheckResult {
    let new_set = data.new_trust_fwd || !data.new_ranges.is_empty();
    let old_set = data.old_trust_fwd || !data.old_ranges.is_empty();

    if new_set && old_set {
        let new_set: std::collections::HashSet<&str> =
            data.new_ranges.iter().map(String::as_str).collect();
        let old_set: std::collections::HashSet<&str> =
            data.old_ranges.iter().map(String::as_str).collect();
        let conflicting = new_set != old_set
            || data.new_trust_fwd != data.old_trust_fwd
            || data.new_hops.is_some();

        if conflicting {
            return CheckResult {
                name: "proxy_config_conflict",
                status: CheckStatus::Warn,
                detail: Some(
                    "[security.trusted_proxies] and [security.rate_limit] trusted proxy \
                     fields are both set with conflicting values."
                        .into(),
                ),
                hint: Some(
                    "Remove the deprecated rate_limit.trusted_proxies / \
                     rate_limit.trust_forwarded_headers fields and keep only \
                     [security.trusted_proxies]",
                ),
            };
        }
    }

    CheckResult {
        name: "proxy_config_conflict",
        status: CheckStatus::Pass,
        detail: None,
        hint: None,
    }
}

pub fn check_trusted_hosts_impl(hosts: &[String], is_production: bool) -> CheckResult {
    let normalized: Vec<String> = hosts
        .iter()
        .map(|h| h.trim().to_owned())
        .filter(|h| !h.is_empty())
        .collect();
    if normalized.is_empty() {
        return if is_production {
            CheckResult {
                name: "trusted_hosts",
                status: CheckStatus::Fail,
                detail: Some("trusted hosts list is empty in production".into()),
                hint: Some(
                    "Set [security.trusted_hosts] hosts = [\"example.com\"] or \
                     AUTUMN_SECURITY__TRUSTED_HOSTS__HOSTS",
                ),
            }
        } else {
            CheckResult {
                name: "trusted_hosts",
                status: CheckStatus::Warn,
                detail: Some("trusted hosts list is empty".into()),
                hint: Some(
                    "Set [security.trusted_hosts] hosts to prevent Host-header rebinding attacks",
                ),
            }
        };
    }

    if normalized.iter().any(|h| h == "*") {
        return CheckResult {
            name: "trusted_hosts",
            status: CheckStatus::Warn,
            detail: Some("trusted hosts wildcard '*' disables host-header allow-listing".into()),
            hint: Some("Prefer explicit hosts in production to fail closed"),
        };
    }

    CheckResult {
        name: "trusted_hosts",
        status: CheckStatus::Pass,
        detail: Some(format!(
            "trusted hosts configured ({} entries)",
            normalized.len()
        )),
        hint: None,
    }
}

/// The resolved state of `[server.tls]` for the direct-HTTPS doctor check
/// (issue #1603). Constructed offline (from `autumn.toml` + the referenced
/// files, no network, no server boot) so [`check_tls_impl`] can grade it purely.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TlsDoctorData {
    /// No `[server.tls]` section — the app serves plain HTTP.
    NotConfigured,
    /// Configured, the cert + key loaded and matched, and the leaf certificate
    /// expires in `days_until_expiry` days (negative once already expired).
    ///
    /// Only constructed when the CLI is built with the `tls` feature (the
    /// offline inspection lives behind it); `check_tls_impl` still grades it in
    /// every build (and the unit tests exercise it), hence the conditional
    /// `dead_code` allow for the feature-less build.
    #[cfg_attr(not(feature = "tls"), allow(dead_code))]
    Healthy {
        /// Whether the leaf certificate is not yet valid — its `notBefore` lies
        /// in the future. Such a certificate fails every handshake until its
        /// window opens, so the runtime rejects it at startup; doctor grades it a
        /// failure, symmetric to `expired`. Checked before `expired` (a cert
        /// cannot be both), so the pass/fail decision keys off this flag first.
        not_yet_valid: bool,
        /// Whether the leaf certificate has already expired, decided from the
        /// raw `notAfter` timestamp rather than the truncated `days_until_expiry`
        /// bucket. A certificate expired less than 24h ago buckets to `0` days
        /// but must still grade as a failure, matching the runtime which rejects
        /// it at startup — so the pass/fail decision keys off this flag.
        expired: bool,
        /// Whole days until the leaf certificate's `notAfter` (negative if past).
        /// Used only for the human-readable message, never the grade.
        days_until_expiry: i64,
    },
    /// Configured, but the cert/key could not be loaded or validated (missing
    /// file, unparseable PEM, key/cert mismatch, …). `detail` is the reason.
    Invalid {
        /// Human-readable failure reason.
        detail: String,
    },
    /// Configured, but this CLI was built without the `tls` feature, so it
    /// cannot inspect the certificate. Only constructed in the feature-less
    /// build; graded in every build (and unit-tested), hence the conditional
    /// `dead_code` allow when the `tls` feature is on.
    #[cfg_attr(feature = "tls", allow(dead_code))]
    FeatureDisabled,
}

/// Grade the resolved `[server.tls]` state (pure, injectable for tests).
///
/// - Not configured → **Pass** (serving plain HTTP is a valid choice).
/// - Built without the `tls` feature → **Warn** (cannot diagnose; do not
///   silently omit the check).
/// - Cert/key invalid or missing → **Fail**.
/// - Leaf certificate not yet valid (`notBefore` in the future) → **Fail**.
/// - Leaf certificate already expired → **Fail**.
/// - Leaf certificate expiring within 30 days → **Warn**.
/// - Otherwise → **Pass**.
#[must_use]
pub fn check_tls_impl(data: &TlsDoctorData) -> CheckResult {
    match data {
        TlsDoctorData::NotConfigured => CheckResult {
            name: "tls",
            status: CheckStatus::Pass,
            detail: Some("no [server.tls] configured; serving plain HTTP".into()),
            hint: None,
        },
        TlsDoctorData::FeatureDisabled => CheckResult {
            name: "tls",
            status: CheckStatus::Warn,
            detail: Some(
                "[server.tls] is configured but this autumn CLI was built without the `tls` \
                 feature, so the certificate could not be inspected"
                    .into(),
            ),
            hint: Some("Rebuild the autumn CLI with the `tls` feature to enable TLS diagnostics"),
        },
        TlsDoctorData::Invalid { detail } => CheckResult {
            name: "tls",
            status: CheckStatus::Fail,
            detail: Some(detail.clone()),
            hint: Some(
                "Fix [server.tls] cert_path/key_path: ensure both files exist, are valid PEM, \
                 and the key matches the certificate",
            ),
        },
        TlsDoctorData::Healthy {
            not_yet_valid: true,
            ..
        } => CheckResult {
            name: "tls",
            status: CheckStatus::Fail,
            detail: Some(
                "the [server.tls] leaf certificate is not yet valid (its notBefore is in the \
                 future)"
                    .into(),
            ),
            hint: Some(
                "Wait for the certificate's validity window to open or install a currently-valid \
                 certificate; a not-yet-valid certificate fails every TLS handshake",
            ),
        },
        TlsDoctorData::Healthy {
            expired: true,
            days_until_expiry,
            ..
        } => CheckResult {
            name: "tls",
            status: CheckStatus::Fail,
            detail: Some(format!(
                "the [server.tls] leaf certificate expired {} day(s) ago",
                days_until_expiry.abs()
            )),
            hint: Some("Renew the certificate; an expired certificate fails every TLS handshake"),
        },
        TlsDoctorData::Healthy {
            expired: false,
            days_until_expiry,
            ..
        } if *days_until_expiry <= 30 => CheckResult {
            name: "tls",
            status: CheckStatus::Warn,
            detail: Some(format!(
                "the [server.tls] leaf certificate expires in {days_until_expiry} day(s)"
            )),
            hint: Some("Renew the certificate soon to avoid downtime"),
        },
        TlsDoctorData::Healthy {
            days_until_expiry, ..
        } => CheckResult {
            name: "tls",
            status: CheckStatus::Pass,
            detail: Some(format!(
                "[server.tls] certificate valid ({days_until_expiry} day(s) until expiry)"
            )),
            hint: None,
        },
    }
}
