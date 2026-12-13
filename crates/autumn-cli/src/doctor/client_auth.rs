//! Client certificate authentication checks.

use super::types::{CheckResult, CheckStatus};

/// Days before a client CA's `notAfter` at which doctor starts warning.
///
/// Same window as the server certificate's: a CA rotation is slower to arrange
/// than a leaf renewal, so a month's notice is the floor, not the target.
pub(super) const CLIENT_CA_EXPIRY_WARN_DAYS: i64 = 30;

/// The resolved state of `[server.tls.client_auth]` for the mTLS doctor check
/// (issue #1640). Constructed offline (from `autumn.toml` + the referenced
/// bundle and CRL, no network, no server boot) so [`check_client_auth_impl`]
/// can grade it purely.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientAuthDoctorData {
    /// No `[server.tls.client_auth]` section — server-only TLS.
    NotConfigured,
    /// The section is present but `mode = "off"`, so no certificate is ever
    /// requested.
    ModeOff,
    /// Configured, but this CLI was built without the `tls` feature, so the
    /// bundle could not be inspected. Only constructed in the feature-less
    /// build; graded (and unit-tested) in every build.
    #[cfg_attr(feature = "tls", allow(dead_code))]
    FeatureDisabled,
    /// Configured, but the bundle or CRL could not be loaded (missing file,
    /// unparseable PEM, empty bundle, …). `detail` is the reason.
    Invalid {
        /// Human-readable failure reason.
        detail: String,
    },
    /// Configured and loadable. Only constructed under the `tls` feature.
    #[cfg_attr(not(feature = "tls"), allow(dead_code))]
    Healthy {
        /// Listener mode, `optional` or `required`.
        mode: String,
        /// Subject DNs of CAs in the bundle that have already expired.
        expired_cas: Vec<String>,
        /// `(subject, days)` for CAs inside the near-expiry window.
        near_expiry_cas: Vec<(String, i64)>,
        /// How many CAs the bundle holds.
        ca_count: usize,
        /// Whether a CRL is configured, and whether its `nextUpdate` has passed.
        crl_stale: Option<bool>,
        /// Subject DNs of the CAs in the bundle that no CRL in the configured
        /// CRL file is issued by (issue #2706). Empty when no CRL is
        /// configured. Once any CRL is configured, the runtime refuses
        /// handshakes whose revocation status is unknown, so these CAs'
        /// clients would be rejected — and the server refuses to boot on this,
        /// so `--strict` fails the run.
        crl_coverage_gaps: Vec<String>,
        /// How many route prefixes demand a certificate.
        required_path_count: usize,
    },
}

/// Grade the resolved `[server.tls.client_auth]` state (pure, injectable for
/// tests).
///
/// - Not configured, or `mode = "off"` → **Pass** (server-only TLS is a valid
///   choice).
/// - Built without the `tls` feature → **Warn** (cannot diagnose; do not
///   silently omit the check).
/// - Bundle or CRL missing/unparseable/empty → **Fail** (the runtime refuses to
///   boot on exactly these).
/// - Any CA in the bundle already expired → **Fail**: it verifies nothing, so a
///   bundle of only-expired CAs rejects every client.
/// - A CRL set that does not cover every CA in the bundle, a CA expiring
///   within 30 days, a stale CRL, or `optional` with no route requiring a
///   certificate → **Warn**. The coverage gap is the severest Warn: the
///   runtime refuses to boot on it, so `--strict` fails the run.
/// - Otherwise → **Pass**.
#[must_use]
pub fn check_client_auth_impl(data: &ClientAuthDoctorData) -> CheckResult {
    match data {
        ClientAuthDoctorData::NotConfigured => CheckResult {
            name: "tls_client_auth",
            status: CheckStatus::Pass,
            detail: Some(
                "no [server.tls.client_auth] configured; the listener does not request client \
                 certificates"
                    .into(),
            ),
            hint: None,
        },
        ClientAuthDoctorData::ModeOff => CheckResult {
            name: "tls_client_auth",
            status: CheckStatus::Pass,
            detail: Some(
                "[server.tls.client_auth] mode = \"off\"; no client certificate is requested"
                    .into(),
            ),
            hint: None,
        },
        ClientAuthDoctorData::FeatureDisabled => CheckResult {
            name: "tls_client_auth",
            status: CheckStatus::Warn,
            detail: Some(
                "[server.tls.client_auth] is configured but this autumn CLI was built without \
                 the `tls` feature, so the CA bundle could not be inspected"
                    .into(),
            ),
            hint: Some("Rebuild the autumn CLI with the `tls` feature to enable mTLS diagnostics"),
        },
        ClientAuthDoctorData::Invalid { detail } => CheckResult {
            name: "tls_client_auth",
            status: CheckStatus::Fail,
            detail: Some(detail.clone()),
            hint: Some(
                "Fix [server.tls.client_auth] ca_bundle_path / crl_path: the files must exist, \
                 be valid PEM, and contain at least one CA (or CRL). The server exits at boot \
                 on this",
            ),
        },
        healthy @ ClientAuthDoctorData::Healthy { .. } => grade_healthy_client_auth(healthy),
    }
}

/// Grade a loadable `[server.tls.client_auth]`, worst problem first.
///
/// Split out of [`check_client_auth_impl`] so each function stays readable; the
/// caller has already handled every not-loadable state, so the fallthrough arm
/// here is unreachable in practice.
/// The `tls_client_auth` result when the CRL set leaves some bundle CAs
/// uncovered (issue #2706): the runtime refuses to boot on this, so doctor
/// warns (and fails under `--strict`).
pub(super) fn grade_crl_coverage_gaps(crl_coverage_gaps: &[String]) -> CheckResult {
    CheckResult {
        name: "tls_client_auth",
        status: CheckStatus::Warn,
        detail: Some(format!(
            "the [server.tls.client_auth] revocation list has no CRL issued by {} — once any \
             CRL is configured, the server refuses handshakes whose revocation status is \
             unknown, so the clients of these CAs would be rejected, and the server refuses \
             to boot on this",
            crl_coverage_gaps.join(", ")
        )),
        hint: Some(
            "Publish a CRL for each CA in the bundle, or remove the uncovered CA. Under \
             `--strict` this warning fails the run, matching the runtime",
        ),
    }
}

pub(super) fn grade_healthy_client_auth(data: &ClientAuthDoctorData) -> CheckResult {
    match data {
        ClientAuthDoctorData::Healthy {
            expired_cas,
            ca_count,
            ..
        } if !expired_cas.is_empty() => CheckResult {
            name: "tls_client_auth",
            status: CheckStatus::Fail,
            detail: Some(format!(
                "{} of {ca_count} CA(s) in the [server.tls.client_auth] bundle have expired: {}",
                expired_cas.len(),
                expired_cas.join(", ")
            )),
            hint: Some(
                "Rotate the client CA: ship the new CA alongside the old in one bundle, \
                 re-issue client certificates, then drop the expired CA. An expired CA verifies \
                 nothing",
            ),
        },
        ClientAuthDoctorData::Healthy {
            crl_coverage_gaps, ..
        } if !crl_coverage_gaps.is_empty() => grade_crl_coverage_gaps(crl_coverage_gaps),
        ClientAuthDoctorData::Healthy {
            crl_stale: Some(true),
            ..
        } => CheckResult {
            name: "tls_client_auth",
            status: CheckStatus::Warn,
            detail: Some(
                "the [server.tls.client_auth] revocation list is stale — its nextUpdate has \
                 passed, so no revocation published since then is being enforced"
                    .into(),
            ),
            hint: Some(
                "Re-publish the CRL from the issuing CA. Autumn keeps honoring a stale list \
                 rather than failing every handshake, so this is silent at runtime",
            ),
        },
        ClientAuthDoctorData::Healthy {
            near_expiry_cas, ..
        } if !near_expiry_cas.is_empty() => CheckResult {
            name: "tls_client_auth",
            status: CheckStatus::Warn,
            detail: Some(format!(
                "client CA(s) expiring within {CLIENT_CA_EXPIRY_WARN_DAYS} days: {}",
                near_expiry_cas
                    .iter()
                    .map(|(subject, days)| format!("{subject} ({days} day(s))"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
            hint: Some(
                "Start the CA rotation now: ship old + new in one bundle, re-issue client \
                 certificates, then drop the old CA",
            ),
        },
        ClientAuthDoctorData::Healthy {
            mode,
            required_path_count: 0,
            ..
        } if mode == "optional" => CheckResult {
            name: "tls_client_auth",
            status: CheckStatus::Warn,
            detail: Some(
                "[server.tls.client_auth] mode = \"optional\" but no route requires a client \
                 certificate, so client auth is configured and enforcing nothing"
                    .into(),
            ),
            hint: Some(
                "Add the mTLS-only routes to required_paths, set mode = \"required\" to lock \
                 the whole listener, or remove the section",
            ),
        },
        ClientAuthDoctorData::Healthy {
            mode,
            ca_count,
            required_path_count,
            ..
        } => CheckResult {
            name: "tls_client_auth",
            status: CheckStatus::Pass,
            detail: Some(format!(
                "[server.tls.client_auth] mode = \"{mode}\" with {ca_count} trusted client \
                 CA(s) and {required_path_count} required route prefix(es)"
            )),
            hint: None,
        },
        // Unreachable: the caller handles every non-`Healthy` state. A warning rather than a panic,
        // so a future variant cannot take doctor down.
        _ => CheckResult {
            name: "tls_client_auth",
            status: CheckStatus::Warn,
            detail: Some("[server.tls.client_auth] could not be graded".into()),
            hint: None,
        },
    }
}
