//! First-class inbound email handling with provider webhooks and routing DSL.
//!
//! Three provider adapters ship in-tree, all available when the `inbound-mail`
//! Cargo feature is enabled:
//! - **Mailgun** — HTTP webhook with HMAC-SHA256 signature (also enable `inbound-mailgun`).
//! - **SES via SNS** — AWS SNS notification with subscription confirmation
//!   (also enable `inbound-ses`).
//! - **Generic** — raw RFC 5322 body for Postfix/relay setups.
//!
//! The `inbound-mailgun` and `inbound-ses` features are additive aliases that
//! imply `inbound-mail`. They exist to signal provider intent in `Cargo.toml`
//! and to allow future provider-specific optional dependencies.
//!
//! # Quick start
//!
//! ```toml
//! # Cargo.toml
//! autumn-web = { version = "...", features = ["inbound-mailgun"] }
//! ```
//!
//! ```rust,ignore
//! use autumn_web::inbound_mail::{InboundEmail, InboundMailEndpointConfig,
//!     InboundMailHandlerInfo, InboundMailRouter, ProcessingMode, RecipientPattern};
//!
//! fn handle_support(email: InboundEmail)
//!     -> std::pin::Pin<Box<dyn std::future::Future<Output = autumn_web::AutumnResult<()>>
//!        + Send + 'static>>
//! {
//!     Box::pin(async move {
//!         tracing::info!(from = %email.from, subject = %email.subject, "inbound support email");
//!         Ok(())
//!     })
//! }
//!
//! autumn_web::app()
//!     .inbound_mail_router(
//!         InboundMailRouter::new()
//!             .endpoint(InboundMailEndpointConfig::mailgun("/inbound/mailgun", "signing-key"))
//!             .handler(InboundMailHandlerInfo {
//!                 name: "support",
//!                 pattern: RecipientPattern::Exact("support@company.com".to_string()),
//!                 processing: ProcessingMode::Background,
//!                 handler: handle_support,
//!             })
//!     )
//!     .routes(routes![...])
//!     .run()
//!     .await;
//! ```

// autumn-determinism-gate: production code in this module must read time and
// mint identifiers through the framework's injected seams (ClockSource /
// Entropy), never `Instant::now()` / `Timestamp::now()` / `SystemTime::now()` /
// `Uuid::new_v4()` directly. See CONTRIBUTING.md "Determinism seam gate"
// (issue #1797). Justify exceptions with
// #[allow(clippy::disallowed_methods, reason = "…")] at the narrowest scope.
#![cfg_attr(not(test), deny(clippy::disallowed_methods))]
// autumn-panic-gate: request-path module — production code path must be panic-free.
// See CONTRIBUTING.md "Request-path panic gate". Justify exceptions with
// #[allow(clippy::<lint>, reason = "…")] at the narrowest scope.
#![cfg_attr(
    not(test),
    deny(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::unreachable,
        clippy::todo,
        clippy::unimplemented,
        clippy::indexing_slicing,
        clippy::string_slice,
        clippy::arithmetic_side_effects,
    )
)]

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use base64::Engine as _;
use bytes::Bytes;
use http::{HeaderMap, StatusCode};
use serde::Deserialize;

// ── SNS signature verification ────────────────────────────────────────────────

#[cfg(feature = "inbound-ses")]
mod sns_verify {
    use super::*;

    /// Largest certificate body to read, in bytes. A real SNS certificate is approximately 2 KiB.
    pub(super) const MAX_CERT_BYTES: u64 = 16 * 1024;

    /// Total time limit for one SNS fetch.
    const FETCH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

    /// A `SigningCertURL` that [`SnsCertUrl::parse`] accepted.
    #[derive(Debug, Clone)]
    pub(super) struct SnsCertUrl(url::Url);

    impl SnsCertUrl {
        /// Accept only `https://sns.<region>.amazonaws.com[.cn]/<name>.pem`.
        ///
        /// The text must be in canonical form. Then the fetch connects to the host that
        /// this check reads.
        pub(super) fn parse(raw: &str) -> Option<Self> {
            let url = parse_sns_url(raw)?;
            let name = url.path().strip_prefix('/')?.strip_suffix(".pem")?;
            let name_ok = !name.is_empty()
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
            let exact = url.query().is_none() && url.fragment().is_none() && url.as_str() == raw;
            (name_ok && exact).then_some(Self(url))
        }

        /// Wrap a URL without the SNS checks. Use this only in tests.
        #[cfg(test)]
        pub(super) const fn unchecked(url: url::Url) -> Self {
            Self(url)
        }
    }

    /// A `SubscribeURL` that [`SnsSubscribeUrl::parse`] accepted.
    #[derive(Debug, Clone)]
    pub(super) struct SnsSubscribeUrl(url::Url);

    impl SnsSubscribeUrl {
        /// Accept only `https://sns.<region>.amazonaws.com[.cn]/?Action=ConfirmSubscription`
        /// with `TopicArn` equal to `expected_topic_arn`.
        pub(super) fn parse(raw: &str, expected_topic_arn: &str) -> Option<Self> {
            let url = parse_sns_url(raw)?;
            if url.path() != "/" || url.fragment().is_some() {
                return None;
            }
            let mut action = None;
            let mut topic = None;
            for (key, value) in url.query_pairs() {
                let slot = if key.eq_ignore_ascii_case("Action") {
                    &mut action
                } else if key.eq_ignore_ascii_case("TopicArn") {
                    &mut topic
                } else {
                    continue;
                };
                // Reject a key that occurs more than one time, in any letter case.
                if slot.replace(value).is_some() {
                    return None;
                }
            }
            let ok = action.as_deref() == Some("ConfirmSubscription")
                && topic.as_deref() == Some(expected_topic_arn);
            ok.then_some(Self(url))
        }

        /// Wrap a URL without the SNS checks. Use this only in tests.
        #[cfg(test)]
        pub(super) const fn unchecked(url: url::Url) -> Self {
            Self(url)
        }
    }

    /// Parse `raw`. Keep it only when its origin is an SNS endpoint.
    ///
    /// Refuse user info, a port, an IP address and any authority text that is not
    /// the same as the parsed host.
    fn parse_sns_url(raw: &str) -> Option<url::Url> {
        let url = url::Url::parse(raw).ok()?;
        let ok = match url.host() {
            Some(url::Host::Domain(host)) => {
                url.scheme() == "https"
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.port().is_none()
                    && is_sns_host(host)
                    && raw
                        .strip_prefix("https://")
                        .and_then(|rest| rest.strip_prefix(host))
                        .is_some_and(|rest| rest.starts_with(['/', '?']))
            }
            _ => false,
        };
        ok.then_some(url)
    }

    /// Return `true` for `sns.<region>.amazonaws.com`, or `sns.cn-<…>.amazonaws.com.cn`.
    fn is_sns_host(host: &str) -> bool {
        let Some(rest) = host.strip_prefix("sns.") else {
            return false;
        };
        let (region, china) = if let Some(region) = rest.strip_suffix(".amazonaws.com.cn") {
            (region, true)
        } else if let Some(region) = rest.strip_suffix(".amazonaws.com") {
            (region, false)
        } else {
            return false;
        };
        is_region(region) && region.starts_with("cn-") == china
    }

    /// Return `true` for an AWS region name, for example `us-east-1` or `us-gov-west-1`.
    fn is_region(label: &str) -> bool {
        let Some((words, number)) = label.rsplit_once('-') else {
            return false;
        };
        words.contains('-')
            && words
                .split('-')
                .all(|w| !w.is_empty() && w.bytes().all(|b| b.is_ascii_lowercase()))
            && !number.is_empty()
            && number.bytes().all(|b| b.is_ascii_digit())
    }

    /// Build the client for SNS fetches. It does not follow redirects or decompress.
    pub(super) fn http_client() -> reqwest::Result<reqwest::Client> {
        http_client_builder().build()
    }

    /// Make the builder that [`http_client`] uses.
    ///
    /// Decompression stays off, also when the app enables a reqwest compression
    /// feature. Otherwise `content_length()` is `None` and every fetch fails.
    pub(super) fn http_client_builder() -> reqwest::ClientBuilder {
        crate::reqwest_tls::client_builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(FETCH_TIMEOUT)
            .no_gzip()
            .no_brotli()
            .no_deflate()
            .no_zstd()
    }

    /// Check the request with the capsule egress guard (#2351).
    ///
    /// This client does not use the capsule HTTP recorder, so the check occurs here.
    #[cfg_attr(not(feature = "reporting"), allow(clippy::unnecessary_wraps))]
    fn guard_egress(url: &url::Url) -> Result<(), StatusCode> {
        #[cfg(feature = "reporting")]
        crate::capsule::guard_egress("inbound mail", "GET", url.as_str()).map_err(|e| {
            tracing::warn!(error = %e, "inbound_mail.ses: egress guard refused the SNS cert fetch");
            StatusCode::SERVICE_UNAVAILABLE
        })?;
        #[cfg(not(feature = "reporting"))]
        let _ = url;
        Ok(())
    }

    /// Fetch the signing certificate PEM.
    ///
    /// Refuse a redirect, a body without `Content-Length` and a body larger than
    /// [`MAX_CERT_BYTES`].
    pub(super) async fn fetch_cert_pem(
        client: &reqwest::Client,
        url: &SnsCertUrl,
    ) -> Result<String, StatusCode> {
        guard_egress(&url.0)?;
        let mut response = client.get(url.0.clone()).send().await.map_err(|e| {
            tracing::error!(error = %e, "inbound_mail.ses: failed to fetch SNS cert");
            StatusCode::BAD_GATEWAY
        })?;
        let status = response.status();
        if status.is_redirection() {
            tracing::warn!(%status, "inbound_mail.ses: SNS cert redirect refused");
            return Err(StatusCode::BAD_GATEWAY);
        }
        if !status.is_success() {
            tracing::error!(
                %status,
                "inbound_mail.ses: SNS cert endpoint returned an error status; \
                 treating as transient so SNS will retry"
            );
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        if response
            .content_length()
            .is_none_or(|len| len > MAX_CERT_BYTES)
        {
            tracing::warn!(
                content_length = ?response.content_length(),
                "inbound_mail.ses: SNS cert has no Content-Length or is too large"
            );
            return Err(StatusCode::BAD_GATEWAY);
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|e| {
            tracing::error!(error = %e, "inbound_mail.ses: failed to read SNS cert body");
            StatusCode::BAD_GATEWAY
        })? {
            let len = body.len().saturating_add(chunk.len());
            if u64::try_from(len).map_or(true, |len| len > MAX_CERT_BYTES) {
                return Err(StatusCode::BAD_GATEWAY);
            }
            body.extend_from_slice(&chunk);
        }
        String::from_utf8(body).map_err(|_| StatusCode::UNAUTHORIZED)
    }

    /// Answer a `SubscriptionConfirmation` with the `SubscribeURL` `raw`.
    ///
    /// A URL that is not an SNS confirmation URL for `topic_arn` gets `400` and no
    /// fetch. Any other URL can cause a blind SSRF.
    pub(super) async fn handle_subscription(
        client: &reqwest::Client,
        raw: &str,
        topic_arn: &str,
    ) -> StatusCode {
        let Some(url) = SnsSubscribeUrl::parse(raw, topic_arn) else {
            tracing::warn!(
                subscribe_url = raw,
                "inbound_mail.ses: SubscribeURL is not an SNS confirmation URL"
            );
            return StatusCode::BAD_REQUEST;
        };
        confirm_subscription(client, &url).await
    }

    /// GET the `SubscribeURL` to confirm the subscription.
    ///
    /// A failed request returns `500`, so SNS sends the confirmation again.
    pub(super) async fn confirm_subscription(
        client: &reqwest::Client,
        url: &SnsSubscribeUrl,
    ) -> StatusCode {
        if let Err(status) = guard_egress(&url.0) {
            return status;
        }
        match client.get(url.0.clone()).send().await {
            Ok(response) if response.status().is_success() => StatusCode::OK,
            Ok(response) => {
                tracing::error!(
                    status = %response.status(),
                    "inbound_mail.ses: SNS subscription confirmation failed"
                );
                StatusCode::INTERNAL_SERVER_ERROR
            }
            Err(e) => {
                tracing::error!(
                    error = %e,
                    "inbound_mail.ses: SNS subscription confirmation fetch failed"
                );
                StatusCode::INTERNAL_SERVER_ERROR
            }
        }
    }

    /// Build the canonical string SNS uses for signing.
    pub(super) fn canonical_string(json: &serde_json::Value, msg_type: &str) -> Option<String> {
        let mut s = String::new();
        let fields: &[&str] = match msg_type {
            "Notification" => &[
                "Message",
                "MessageId",
                "Subject",
                "Timestamp",
                "TopicArn",
                "Type",
            ],
            "SubscriptionConfirmation" | "UnsubscribeConfirmation" => &[
                "Message",
                "MessageId",
                "SubscribeURL",
                "Timestamp",
                "Token",
                "TopicArn",
                "Type",
            ],
            _ => return None,
        };
        for field in fields {
            if let Some(v) = json.get(field).and_then(|v| v.as_str()) {
                s.push_str(field);
                s.push('\n');
                s.push_str(v);
                s.push('\n');
            }
        }
        Some(s)
    }

    // ── Minimal DER parser (X.509 SubjectPublicKeyInfo extraction) ────────────

    fn read_der_length(data: &[u8], pos: &mut usize) -> Option<usize> {
        let first = *data.get(*pos)?;
        *pos = pos.checked_add(1)?;
        if first & 0x80 == 0 {
            return Some(usize::from(first));
        }
        let n = usize::from(first & 0x7f);
        if n == 0 || n > 4 {
            return None;
        }
        let mut len = 0usize;
        for _ in 0..n {
            // `n <= 4`, so the accumulated length never exceeds 32 bits.
            len = len
                .checked_shl(8)?
                .checked_add(usize::from(*data.get(*pos)?))?;
            *pos = pos.checked_add(1)?;
        }
        Some(len)
    }

    fn skip_tlv(data: &[u8], pos: &mut usize) -> Option<()> {
        *pos = pos.checked_add(1)?; // tag
        let len = read_der_length(data, pos)?;
        *pos = pos.checked_add(len).filter(|&e| e <= data.len())?;
        Some(())
    }

    fn enter_sequence(data: &[u8], pos: &mut usize) -> Option<(usize, usize)> {
        if *data.get(*pos)? != 0x30 {
            return None;
        }
        *pos = pos.checked_add(1)?;
        let len = read_der_length(data, pos)?;
        let content_start = *pos;
        *pos = content_start
            .checked_add(len)
            .filter(|&e| e <= data.len())?;
        Some((content_start, len))
    }

    /// Extract the DER-encoded `SubjectPublicKeyInfo` from a DER X.509 certificate.
    pub(super) fn extract_spki_from_der(cert_der: &[u8]) -> Option<Vec<u8>> {
        // Outer Certificate SEQUENCE → TBSCertificate SEQUENCE.
        let mut outer = 0usize;
        let (cert_start, cert_len) = enter_sequence(cert_der, &mut outer)?;
        let tbs_data = cert_der.get(cert_start..cert_start.checked_add(cert_len)?)?;

        let mut tbs = 0usize;
        let (tbs_start, tbs_len) = enter_sequence(tbs_data, &mut tbs)?;
        let tbs_content = tbs_data.get(tbs_start..tbs_start.checked_add(tbs_len)?)?;

        let mut p = 0usize;
        // Skip version [0] EXPLICIT (tag 0xa0) if present.
        if tbs_content.get(p) == Some(&0xa0) {
            skip_tlv(tbs_content, &mut p)?;
        }
        skip_tlv(tbs_content, &mut p)?; // serialNumber
        skip_tlv(tbs_content, &mut p)?; // signature AlgorithmIdentifier
        skip_tlv(tbs_content, &mut p)?; // issuer
        skip_tlv(tbs_content, &mut p)?; // validity
        skip_tlv(tbs_content, &mut p)?; // subject

        // subjectPublicKeyInfo starts here; capture the full TLV.
        let spki_start = p;
        skip_tlv(tbs_content, &mut p)?;
        Some(tbs_content.get(spki_start..p)?.to_vec())
    }

    /// Decode a PEM certificate (first CERTIFICATE block) to DER bytes.
    pub(super) fn pem_to_der(pem: &str) -> Option<Vec<u8>> {
        const BEGIN: &str = "-----BEGIN CERTIFICATE-----";
        const END: &str = "-----END CERTIFICATE-----";

        let (_, after_begin) = pem.split_once(BEGIN)?;
        let (body, _) = after_begin.split_once(END)?;
        let b64: String = body.chars().filter(|c| !c.is_ascii_whitespace()).collect();
        base64::engine::general_purpose::STANDARD.decode(b64).ok()
    }

    /// Verify an RSA PKCS#1 v1.5 signature with SHA-1 or SHA-256.
    pub(super) fn verify_rsa_signature(
        spki_der: &[u8],
        message: &[u8],
        sig: &[u8],
        sig_version: &str,
    ) -> Result<(), ()> {
        use rsa::pkcs1v15::Pkcs1v15Sign;
        use rsa::pkcs8::DecodePublicKey as _;
        use sha2::Digest as _;

        // `Pkcs1v15Sign::new::<Sha256>()` needs the `oid` feature of `sha1` and
        // `sha2`, which this crate does not turn on. Use `new_unprefixed()` and
        // put the DigestInfo DER structure (RFC 8017 §9.2) in front of the hash.
        //
        // SHA-1 DigestInfo prefix: SEQUENCE { SEQUENCE { OID sha1, NULL }, OCTET STRING }
        const SHA1_DI_PREFIX: &[u8] = &[
            0x30, 0x21, 0x30, 0x09, 0x06, 0x05, 0x2b, 0x0e, 0x03, 0x02, 0x1a, 0x05, 0x00, 0x04,
            0x14,
        ];
        // SHA-256 DigestInfo prefix: SEQUENCE { SEQUENCE { OID sha256, NULL }, OCTET STRING }
        const SHA256_DI_PREFIX: &[u8] = &[
            0x30, 0x31, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02,
            0x01, 0x05, 0x00, 0x04, 0x20,
        ];

        let public_key = rsa::PublicKey::from_public_key_der(spki_der).map_err(|_| ())?;
        if sig_version == "2" {
            let hash = sha2::Sha256::digest(message);
            let mut digest_info = SHA256_DI_PREFIX.to_vec();
            digest_info.extend_from_slice(&hash);
            public_key
                .verify(Pkcs1v15Sign::new_unprefixed(), &digest_info, sig)
                .map_err(|_| ())
        } else {
            // SignatureVersion 1 uses SHA-1.
            use sha1::Digest as _;
            let hash = sha1::Sha1::digest(message);
            let mut digest_info = SHA1_DI_PREFIX.to_vec();
            digest_info.extend_from_slice(&hash);
            public_key
                .verify(Pkcs1v15Sign::new_unprefixed(), &digest_info, sig)
                .map_err(|_| ())
        }
    }

    /// Verify the SNS notification signature and the `TopicArn` binding.
    ///
    /// This function checks the certificate URL and the `TopicArn` before it fetches
    /// the certificate. The `TopicArn` check stops a message with a correct signature
    /// from a topic in a different AWS account.
    ///
    /// Set `AUTUMN_SES_SKIP_SNS_VERIFICATION=1` to disable in tests/local dev.
    pub(super) async fn verify(
        json: &serde_json::Value,
        http_client: &reqwest::Client,
        expected_topic_arn: &str,
    ) -> Result<(), StatusCode> {
        #[allow(deprecated)]
        if super::SKIP_SNS_VERIFICATION.load(std::sync::atomic::Ordering::Relaxed) {
            return Ok(());
        }
        if std::env::var("AUTUMN_SES_SKIP_SNS_VERIFICATION")
            .ok()
            .as_deref()
            == Some("1")
        {
            warn_env_bypass_once();
            return Ok(());
        }
        let msg_type = json.get("Type").and_then(|v| v.as_str()).unwrap_or("");
        let cert_url = json
            .get("SigningCertURL")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let sig_b64 = json.get("Signature").and_then(|v| v.as_str()).unwrap_or("");
        let sig_version = json
            .get("SignatureVersion")
            .and_then(|v| v.as_str())
            .unwrap_or("1");

        let Some(cert_url) = SnsCertUrl::parse(cert_url) else {
            tracing::warn!(cert_url, "inbound_mail.ses: invalid SNS SigningCertURL");
            return Err(StatusCode::UNAUTHORIZED);
        };
        let actual_topic_arn = json.get("TopicArn").and_then(|v| v.as_str()).unwrap_or("");
        if actual_topic_arn != expected_topic_arn {
            tracing::warn!(
                expected_topic_arn,
                actual_topic_arn,
                "inbound_mail.ses: TopicArn mismatch — request rejected"
            );
            return Err(StatusCode::UNAUTHORIZED);
        }
        let sig_bytes = base64::engine::general_purpose::STANDARD
            .decode(sig_b64)
            .map_err(|_| StatusCode::UNAUTHORIZED)?;
        let canonical = canonical_string(json, msg_type).ok_or(StatusCode::BAD_REQUEST)?;

        let cert_pem = fetch_cert_pem(http_client, &cert_url).await?;
        let cert_der = pem_to_der(&cert_pem).ok_or_else(|| {
            tracing::error!("inbound_mail.ses: could not parse SNS signing cert PEM");
            StatusCode::UNAUTHORIZED
        })?;
        let spki = extract_spki_from_der(&cert_der).ok_or_else(|| {
            tracing::error!("inbound_mail.ses: could not extract public key from SNS cert");
            StatusCode::UNAUTHORIZED
        })?;
        verify_rsa_signature(&spki, canonical.as_bytes(), &sig_bytes, sig_version).map_err(|()| {
            tracing::warn!("inbound_mail.ses: SNS signature verification failed");
            StatusCode::UNAUTHORIZED
        })
    }

    /// Log once per process that `AUTUMN_SES_SKIP_SNS_VERIFICATION` turned off
    /// SNS authentication. A variable left over from staging is otherwise silent.
    /// The log is an error in a production profile and a warning in all others.
    fn warn_env_bypass_once() {
        static LOGGED: std::sync::Once = std::sync::Once::new();
        LOGGED.call_once(|| {
            let profile = crate::config::resolve_profile(&crate::config::OsEnv);
            if matches!(profile.as_str(), "prod" | "production") {
                tracing::error!(
                    profile = %profile,
                    "inbound_mail.ses: AUTUMN_SES_SKIP_SNS_VERIFICATION=1 turns off SNS \
                     signature verification in a production profile; every SES endpoint \
                     accepts unsigned notifications"
                );
            } else {
                tracing::warn!(
                    profile = %profile,
                    "inbound_mail.ses: AUTUMN_SES_SKIP_SNS_VERIFICATION=1 turns off SNS \
                     signature verification; every SES endpoint accepts unsigned notifications"
                );
            }
        });
    }
}

// ── Test-bypass flag ─────────────────────────────────────────────────────────

/// When set to `true`, SNS signature verification is skipped entirely, for every
/// SES endpoint in the process.
///
/// **Never set this in production.** The flag is process-wide, so one test that
/// sets it turns off verification for every other test in the same binary. Use
/// [`InboundMailRouter::dangerously_skip_sns_verification`] instead: it applies
/// to the endpoints of one router.
#[cfg(feature = "inbound-ses")]
#[deprecated(
    since = "0.11.0",
    note = "process-wide; use `InboundMailRouter::dangerously_skip_sns_verification` (#3781)"
)]
pub static SKIP_SNS_VERIFICATION: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

// ── Signature helpers ─────────────────────────────────────────────────────────

/// Compute the Mailgun HMAC-SHA256 webhook signature.
///
/// Mailgun signs webhooks as `HMAC-SHA256(timestamp || token, signing_key)`.
/// Returns a lowercase hex string (64 characters).
#[must_use]
pub fn compute_mailgun_signature(timestamp: &str, token: &str, signing_key: &str) -> String {
    let mut message = Vec::with_capacity(timestamp.len().saturating_add(token.len()));
    message.extend_from_slice(timestamp.as_bytes());
    message.extend_from_slice(token.as_bytes());
    crate::security::config::hmac_sha256_hex(signing_key.as_bytes(), &message)
}

// ── Core email type ───────────────────────────────────────────────────────────

/// A parsed inbound email message received via webhook or relay.
#[derive(Debug, Clone)]
pub struct InboundEmail {
    /// Sender address (From header).
    pub from: String,
    /// To recipients.
    pub to: Vec<String>,
    /// CC recipients.
    pub cc: Vec<String>,
    /// Message subject.
    pub subject: String,
    /// Plain-text body, if present.
    pub text_body: Option<String>,
    /// HTML body, if present.
    pub html_body: Option<String>,
    /// All message headers keyed by lower-cased name.
    pub headers: HashMap<String, String>,
    /// Parsed attachments.
    pub attachments: Vec<Attachment>,
    /// Provider spam verdict, when reported.
    pub spam_report: Option<SpamReport>,
    /// Raw RFC 5322 bytes of the original message.
    pub raw: Bytes,
    /// Plus-address tag captured by the routing DSL (e.g. `ticket-42` from
    /// `replies+ticket-42@app.example`).
    pub plus_token: Option<String>,
    /// Set to `true` only when the provider's top-level webhook field
    /// (e.g. Mailgun's `X-Mailgun-Bounced-Address` form field) signals a
    /// bounce.  Never derived from forwarded message headers so that a sender
    /// cannot spoof bounce routing by injecting that header into their email.
    pub is_bounce: bool,
    /// The provider-reported address that hard-bounced (e.g. Mailgun's
    /// `X-Mailgun-Bounced-Address` form field). Present only on bounce webhooks;
    /// this is the *failed recipient*, distinct from `to` (which carries the
    /// app's own inbound address on a bounce). Feeds the mail suppression list
    /// (issue #1247) via
    /// [`suppression::record_inbound`](crate::mail::suppression::record_inbound).
    pub bounced_address: Option<String>,
    /// The outbound recipient who filed a spam **complaint** (a feedback-loop /
    /// FBL event), as reported by the provider. Mirrors [`bounced_address`]:
    /// present only when the parsed payload carries a genuine complainant
    /// address, and — like `bounced_address` — never derived from `to` (which
    /// on an inbound webhook is the app's own inbound address, not the
    /// complainer). `None` for the current [`InboundMailProvider`] parsers,
    /// which surface an inbound *spam verdict* (`X-Mailgun-Sflag`) rather than
    /// an outbound FBL complaint; feeds
    /// [`suppression::record_inbound`](crate::mail::suppression::record_inbound)
    /// with [`SuppressionReason::Complaint`](crate::mail::suppression::SuppressionReason::Complaint)
    /// when a future/provider-specific parser populates it.
    ///
    /// [`bounced_address`]: Self::bounced_address
    pub complained_address: Option<String>,
}

impl InboundEmail {
    /// Return the captured plus-address tag, if any.
    #[must_use]
    pub fn plus_token(&self) -> Option<&str> {
        self.plus_token.as_deref()
    }

    /// Return the primary To address, if any.
    #[must_use]
    pub fn primary_recipient(&self) -> Option<&str> {
        self.to.first().map(String::as_str)
    }
}

/// An email attachment.
#[derive(Debug, Clone)]
pub struct Attachment {
    /// Filename from Content-Disposition, if present.
    pub filename: Option<String>,
    /// MIME content type.
    pub content_type: String,
    /// Raw attachment bytes.
    pub data: Bytes,
}

/// Provider spam report.
#[derive(Debug, Clone)]
pub struct SpamReport {
    /// Numeric spam score (higher = more likely spam).
    pub score: Option<f64>,
    /// Provider verdict string (e.g. `"Yes"`, `"No"`, `"Neutral"`).
    pub verdict: Option<String>,
}

// ── Provider enum ─────────────────────────────────────────────────────────────

/// The webhook provider that sends inbound mail to this endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InboundMailProvider {
    /// Mailgun HTTP webhook with HMAC-SHA256 signature verification.
    Mailgun,
    /// AWS SES delivered via SNS notification.
    Ses,
    /// Generic RFC 5322 raw-body endpoint (no provider-specific signature).
    #[default]
    Generic,
}

// ── Processing mode ───────────────────────────────────────────────────────────

/// Controls when the webhook returns 200 relative to handler execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProcessingMode {
    /// Wait for the handler to complete before responding 200.
    Sync,
    /// Return 200 immediately; run the handler in a background Tokio task.
    #[default]
    Background,
}

// ── Endpoint configuration ────────────────────────────────────────────────────

/// Configuration for one inbound mail HTTP endpoint.
///
/// Each endpoint configuration creates one POST route (e.g.
/// `POST /inbound/mailgun`) that verifies the provider signature and
/// dispatches the parsed email to the registered handlers.
#[derive(Debug, Clone)]
pub struct InboundMailEndpointConfig {
    /// Route path (e.g. `"/inbound/mailgun"`).
    pub path: String,
    /// Which provider sends to this endpoint.
    pub provider: InboundMailProvider,
    /// Current signing key (literal value).
    pub signing_key: Option<String>,
    /// Environment variable that holds the signing key at startup.
    pub signing_key_env: Option<String>,
    /// Default processing mode for all handlers on this endpoint.
    ///
    /// Note: this field is reserved for future use. Dispatch currently
    /// honours each [`InboundMailHandlerInfo::processing`] value directly;
    /// the endpoint-level default is not yet applied automatically.
    pub processing: ProcessingMode,
    /// Expected SNS `TopicArn` for SES endpoints. **Required** — an SES
    /// endpoint without one rejects every request.
    ///
    /// When set, the SNS signature verifier rejects any notification whose
    /// `TopicArn` field does not match this value (401).  This prevents a
    /// validly-signed message from a *different* SNS topic (possibly owned by
    /// another AWS account) from being accepted.
    ///
    /// Leaving it `None` does **not** skip the topic check: without an
    /// expected ARN there is nothing to bind to, so the endpoint fails closed
    /// and answers 503 to every request, logging an error naming the path at
    /// startup. Set it with [`with_topic_arn`](Self::with_topic_arn).
    pub topic_arn: Option<String>,
}

impl Default for InboundMailEndpointConfig {
    fn default() -> Self {
        Self {
            path: "/inbound/mail".to_string(),
            provider: InboundMailProvider::Generic,
            signing_key: None,
            signing_key_env: None,
            processing: ProcessingMode::Background,
            topic_arn: None,
        }
    }
}

impl InboundMailEndpointConfig {
    /// Mailgun webhook endpoint with an explicit signing key.
    #[must_use]
    pub fn mailgun(path: impl Into<String>, signing_key: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            provider: InboundMailProvider::Mailgun,
            signing_key: Some(signing_key.into()),
            signing_key_env: None,
            processing: ProcessingMode::Background,
            topic_arn: None,
        }
    }

    /// AWS SES via SNS endpoint.
    ///
    /// No signing key is configured here: SNS subscription confirmation is
    /// handled automatically, and SNS message authenticity is verified by
    /// checking the notification's RSA `Signature` against the certificate at
    /// its `SigningCertURL` (which must itself be an `sns.<region>.amazonaws.com`
    /// URL). The message type is read from the body's `Type` field; request
    /// headers are not consulted.
    ///
    /// You must call [`.with_topic_arn`](Self::with_topic_arn) to restrict
    /// accepted notifications to your application's SNS topic. This is not a
    /// production-only hardening step: an SES endpoint with no expected ARN
    /// answers 503 to every request, in every profile, because without one any
    /// AWS account could subscribe this endpoint to a topic of their own and
    /// deliver validly-signed payloads.
    #[must_use]
    pub fn ses(path: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            provider: InboundMailProvider::Ses,
            signing_key: None,
            signing_key_env: None,
            processing: ProcessingMode::Background,
            topic_arn: None,
        }
    }

    /// Restrict this SES endpoint to notifications from a specific SNS topic.
    ///
    /// The `TopicArn` in each notification is checked against `arn` after
    /// signature verification.  Notifications from any other topic are
    /// rejected with 401.
    #[must_use]
    pub fn with_topic_arn(mut self, arn: impl Into<String>) -> Self {
        self.topic_arn = Some(arn.into());
        self
    }

    /// Generic RFC 5322 raw-body endpoint with optional HMAC signing.
    ///
    /// When `signing_key` / `signing_key_env` is set, the handler verifies
    /// `X-Inbound-Signature: HMAC-SHA256(key, body)` before parsing.
    ///
    /// This constructor sets **neither**, so by default the endpoint verifies
    /// nothing: every body that arrives is parsed and dispatched to the
    /// registered handlers. That suits a relay reachable only on a private
    /// network; on anything an attacker can POST to it is a forged-mail hole.
    /// Set `signing_key` or `signing_key_env` before exposing the route.
    #[must_use]
    pub fn generic(path: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            provider: InboundMailProvider::Generic,
            signing_key: None,
            signing_key_env: None,
            processing: ProcessingMode::Background,
            topic_arn: None,
        }
    }

    /// Resolve the signing key: literal value first, then env var.
    #[must_use]
    pub fn resolve_signing_key(&self) -> Option<String> {
        if self.signing_key.is_some() {
            return self.signing_key.clone();
        }
        self.signing_key_env
            .as_deref()
            .and_then(|var| std::env::var(var).ok())
    }
}

// ── Routing DSL ───────────────────────────────────────────────────────────────

/// Recipient address matching rule.
///
/// Handlers are tried in registration order; the first matching pattern wins.
#[derive(Debug, Clone)]
pub enum RecipientPattern {
    /// Exact address match (case-insensitive, e.g. `"support@company.com"`).
    Exact(String),
    /// Local-part prefix match.
    ///
    /// Matches any address whose local part (before `@`) starts with the given
    /// prefix. `"ticket"` matches `"ticket@example.com"` and
    /// `"ticket+123@example.com"`.
    LocalPrefix(String),
    /// Plus-address routing: `"{local}+{token}@{domain}"`.
    ///
    /// The captured `{token}` is available via [`InboundEmail::plus_token()`].
    /// When `domain` is `None` any domain matches.
    PlusAddress {
        /// Local part before the `+` (e.g. `"replies"`).
        local: String,
        /// Optional domain restriction (e.g. `"app.example"`).
        domain: Option<String>,
    },
    /// Matches every incoming message unconditionally.
    Any,
}

impl RecipientPattern {
    /// Return `true` if this pattern matches `address`.
    #[must_use]
    pub fn matches(&self, address: &str) -> bool {
        let lower = address.to_ascii_lowercase();
        match self {
            Self::Exact(expected) => lower == expected.to_ascii_lowercase(),
            Self::LocalPrefix(prefix) => {
                local_part(&lower).starts_with(&prefix.to_ascii_lowercase() as &str)
            }
            Self::PlusAddress { local, domain } => {
                let Some((addr_local, addr_domain)) = split_address(&lower) else {
                    return false;
                };
                let prefix = format!("{}+", local.to_ascii_lowercase());
                if !addr_local.starts_with(&prefix) {
                    return false;
                }
                domain
                    .as_ref()
                    .is_none_or(|dom| addr_domain == dom.to_ascii_lowercase())
            }
            Self::Any => true,
        }
    }

    /// Extract the plus-address token from `address` if this is a
    /// [`PlusAddress`](Self::PlusAddress) pattern and the address matches.
    ///
    /// The returned token preserves its original casing.
    #[must_use]
    pub fn extract_token(&self, address: &str) -> Option<String> {
        let Self::PlusAddress { local, domain } = self else {
            return None;
        };
        let lower = address.to_ascii_lowercase();
        let (addr_local_lower, addr_domain) = split_address(&lower)?;
        if let Some(dom) = domain
            && addr_domain != dom.to_ascii_lowercase()
        {
            return None;
        }
        let prefix = format!("{}+", local.to_ascii_lowercase());
        if !addr_local_lower.starts_with(&prefix) {
            return None;
        }
        // Extract from the original address so the token's casing is preserved.
        let (orig_local, _) = split_address(address)?;
        orig_local.get(prefix.len()..).map(str::to_string)
    }
}

/// Split an address into `(local-part, domain)` at the **last** `@`.
///
/// The last `@` — not the first — is load bearing: a quoted local part may
/// legally contain one (`"x@y"@example.com`).
fn split_address(addr: &str) -> Option<(&str, &str)> {
    addr.rsplit_once('@')
}

/// The local part of an address (everything before the **last** `@`), or the
/// whole string when there is no `@`.
fn local_part(addr: &str) -> &str {
    addr.rsplit_once('@').map_or(addr, |(local, _)| local)
}

// ── Handler types ─────────────────────────────────────────────────────────────

/// Async inbound mail handler function.
pub type InboundMailHandlerFn =
    fn(InboundEmail) -> Pin<Box<dyn Future<Output = crate::AutumnResult<()>> + Send + 'static>>;

/// A registered inbound mail handler with its routing metadata.
pub struct InboundMailHandlerInfo {
    /// Unique handler name used in logs and diagnostics.
    pub name: &'static str,
    /// Recipient pattern this handler matches.
    pub pattern: RecipientPattern,
    /// Whether to await the handler (Sync) or spawn it (Background).
    pub processing: ProcessingMode,
    /// The async handler function.
    pub handler: InboundMailHandlerFn,
}

// ── Router ────────────────────────────────────────────────────────────────────

/// Inbound mail router that wires webhook endpoints to handler functions.
///
/// Create with [`InboundMailRouter::new()`], chain builder methods, then pass
/// to [`AppBuilder::inbound_mail_router`](crate::app::AppBuilder::inbound_mail_router).
pub struct InboundMailRouter {
    pub(crate) endpoints: Vec<InboundMailEndpointConfig>,
    pub(crate) handlers: Vec<InboundMailHandlerInfo>,
    pub(crate) fallback: Option<InboundMailHandlerFn>,
    pub(crate) bounce_handler: Option<InboundMailHandlerFn>,
    pub(crate) spam_handler: Option<InboundMailHandlerFn>,
    pub(crate) skip_sns_verification: bool,
}

impl Default for InboundMailRouter {
    fn default() -> Self {
        Self::new()
    }
}

impl InboundMailRouter {
    /// Create a new, empty router.
    #[must_use]
    pub fn new() -> Self {
        Self {
            endpoints: Vec::new(),
            handlers: Vec::new(),
            fallback: None,
            bounce_handler: None,
            spam_handler: None,
            skip_sns_verification: false,
        }
    }

    /// Add a provider endpoint. One HTTP POST route is created per call.
    #[must_use]
    pub fn endpoint(mut self, config: InboundMailEndpointConfig) -> Self {
        self.endpoints.push(config);
        self
    }

    /// Register a handler. Evaluated in registration order.
    #[must_use]
    pub fn handler(mut self, info: InboundMailHandlerInfo) -> Self {
        self.handlers.push(info);
        self
    }

    /// Register a catch-all fallback for messages that no handler matches.
    #[must_use]
    pub fn fallback(mut self, f: InboundMailHandlerFn) -> Self {
        self.fallback = Some(f);
        self
    }

    /// Register a handler for bounce events.
    ///
    /// Bounce detection is provider-specific. For Mailgun, the presence of
    /// an `X-Mailgun-Bounced-Address` form field signals a bounce event.
    #[must_use]
    pub fn on_bounce(mut self, f: InboundMailHandlerFn) -> Self {
        self.bounce_handler = Some(f);
        self
    }

    /// Register a handler invoked when the provider marks the message as spam
    /// (e.g. `X-Mailgun-Sflag: Yes`). This is a provider-side spam verdict, not
    /// a user-initiated complaint/FBL event.
    #[must_use]
    pub fn on_spam(mut self, f: InboundMailHandlerFn) -> Self {
        self.spam_handler = Some(f);
        self
    }

    /// Turn off SNS signature verification on the SES endpoints of this router.
    ///
    /// **Never call this in production.** The endpoints then accept a forged
    /// notification from anyone who can POST to them. The `TopicArn` binding is
    /// skipped too, because it is part of the same check. Use it in a test that
    /// posts unsigned SNS fixtures. It applies to this router only, so other
    /// routers in the same process keep their verification. Mailgun and generic
    /// endpoints are not affected.
    #[must_use]
    pub const fn dangerously_skip_sns_verification(mut self) -> Self {
        self.skip_sns_verification = true;
        self
    }

    /// Dispatch a parsed email to the first matching handler.
    ///
    /// Evaluation order:
    /// 1. Bounce handler (when `x-mailgun-bounced-address` header present).
    /// 2. Spam handler (when provider spam verdict is `"yes"`).
    /// 3. Registered handlers, in order.
    /// 4. Fallback handler, if registered.
    /// 5. Log + drop with a `WARN` trace.
    pub(crate) async fn dispatch(&self, mut email: InboundEmail) -> crate::AutumnResult<()> {
        // `is_bounce` comes from the provider's webhook field, never from forwardable headers.
        if email.is_bounce
            && let Some(handler) = self.bounce_handler
        {
            return handler(email).await;
        }

        // Provider-side spam verdict, e.g. `X-Mailgun-Sflag: Yes`.
        if email
            .spam_report
            .as_ref()
            .and_then(|r| r.verdict.as_deref())
            .is_some_and(|v| v.eq_ignore_ascii_case("yes"))
            && let Some(handler) = self.spam_handler
        {
            return handler(email).await;
        }

        for info in &self.handlers {
            // Any pattern must fire even when email.to is empty (e.g. Bcc-only delivery).
            let matched = if matches!(info.pattern, RecipientPattern::Any) {
                Some(email.to.first().cloned().unwrap_or_default())
            } else {
                email.to.iter().find(|r| info.pattern.matches(r)).cloned()
            };
            if let Some(recipient) = matched {
                if let Some(token) = info.pattern.extract_token(&recipient) {
                    email.plus_token = Some(token);
                }
                match info.processing {
                    ProcessingMode::Sync => return (info.handler)(email).await,
                    ProcessingMode::Background => {
                        let fut = (info.handler)(email);
                        tokio::spawn(async move {
                            if let Err(e) = fut.await {
                                tracing::error!(error = %e, "inbound_mail: background handler error");
                            }
                        });
                        return Ok(());
                    }
                }
            }
        }

        if let Some(fallback) = self.fallback {
            return fallback(email).await;
        }

        tracing::warn!(
            from = %email.from,
            to = ?email.to,
            subject = %email.subject,
            "inbound_mail.unmatched: no handler matched; message dropped"
        );
        Ok(())
    }
}

// ── Provider parsing ──────────────────────────────────────────────────────────

fn subtle_eq(a: &[u8], b: &[u8]) -> bool {
    use subtle::ConstantTimeEq as _;
    a.ct_eq(b).into()
}

/// Strip a display-name from an RFC 5322 address, returning only the addr-spec.
///
/// `"Support <support@company.com>"` → `"support@company.com"`
/// `"<support@company.com>"` → `"support@company.com"`
/// `"support@company.com"` → `"support@company.com"` (unchanged)
fn extract_addr_spec(addr: &str) -> String {
    // The `>` is searched for only after the first `<`, so a stray `>` before it is not
    // stripped: `>bogus< <a@b.com>` yields `<a@b.com`.
    if let Some((_, after_angle)) = addr.split_once('<')
        && let Some((inner, _)) = after_angle.split_once('>')
    {
        return inner.trim().to_string();
    }
    addr.trim().to_string()
}

fn parse_address_list(s: &str) -> Vec<String> {
    if s.is_empty() {
        return Vec::new();
    }
    s.split(',')
        .map(str::trim)
        .filter(|a| !a.is_empty())
        .map(extract_addr_spec)
        .collect()
}

/// How far a Mailgun `timestamp` may be from now, in seconds.
const MAILGUN_WINDOW_SECS: u64 = 300;

/// Parse and authenticate a Mailgun webhook form POST.
///
/// Returns `Ok(InboundEmail)` on valid signature, `Err(401)` on failure.
pub(crate) fn parse_mailgun(
    form: &HashMap<String, String>,
    signing_key: &str,
    file_parts: Vec<Attachment>,
) -> Result<InboundEmail, StatusCode> {
    // With an empty key anyone can compute a valid signature.
    if signing_key.is_empty() {
        tracing::error!("inbound_mail.mailgun: signing key is empty; rejecting request");
        return Err(StatusCode::INTERNAL_SERVER_ERROR);
    }

    let timestamp = form.get("timestamp").map_or("", String::as_str);
    let token = form.get("token").map_or("", String::as_str);
    let signature = form.get("signature").map_or("", String::as_str);

    // Reject stale or future timestamps (5-minute window) to block replay attacks.
    let ts: i64 = timestamp.parse().map_err(|_| {
        tracing::warn!("inbound_mail.mailgun: missing or non-numeric timestamp");
        StatusCode::UNAUTHORIZED
    })?;
    let now = crate::time::clock_unix_secs(&crate::time::AmbientClock).cast_signed();
    // `abs_diff` cannot overflow; `(now - ts).abs()` panics in debug builds for `ts = i64::MIN`.
    if now.abs_diff(ts) > MAILGUN_WINDOW_SECS {
        tracing::warn!("inbound_mail.mailgun: timestamp outside 5-minute window");
        return Err(StatusCode::UNAUTHORIZED);
    }

    let expected = compute_mailgun_signature(timestamp, token, signing_key);
    if !subtle_eq(expected.as_bytes(), signature.as_bytes()) {
        tracing::warn!("inbound_mail.mailgun: invalid signature — request rejected");
        return Err(StatusCode::UNAUTHORIZED);
    }

    let from = form.get("from").cloned().unwrap_or_default();
    // Recipients are the `To` header plus Mailgun's envelope `recipient` field.
    let mut to = parse_address_list(form.get("to").map_or("", String::as_str));
    for addr in parse_address_list(form.get("recipient").map_or("", String::as_str)) {
        if !to.contains(&addr) {
            to.push(addr);
        }
    }
    let cc = parse_address_list(
        form.get("Cc")
            .or_else(|| form.get("cc"))
            .map_or("", String::as_str),
    );
    let subject = form.get("subject").cloned().unwrap_or_default();
    let text_body = form.get("body-plain").cloned().filter(|s| !s.is_empty());
    let html_body = form.get("body-html").cloned().filter(|s| !s.is_empty());

    let headers = parse_mailgun_headers(form.get("message-headers").map_or("", String::as_str));

    // Trust only the provider's top-level webhook field, never message headers, which a
    // sender can forge.
    let bounced_address = form
        .get("X-Mailgun-Bounced-Address")
        .or_else(|| form.get("x-mailgun-bounced-address"))
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let is_bounce = bounced_address.is_some();

    // URL-encoded deliveries carry no file parts, only `attachment-count` /
    // `attachment-{n}` metadata.
    let attachments = if file_parts.is_empty() {
        mailgun_attachment_stubs(form)
    } else {
        file_parts
    };

    Ok(InboundEmail {
        from,
        to,
        cc,
        subject,
        text_body,
        html_body,
        headers,
        attachments,
        spam_report: mailgun_spam_report(form),
        raw: form
            .get("body-mime")
            .map(|s| Bytes::from(s.as_bytes().to_vec()))
            .unwrap_or_default(),
        plus_token: None,
        is_bounce,
        bounced_address,
        // Mailgun's inbound payload has no complainant address: `X-Mailgun-Sflag` is an
        // inbound spam score, not a feedback-loop complaint.
        complained_address: None,
    })
}

/// Build the [`SpamReport`] from Mailgun's spam form fields, if any are present.
fn mailgun_spam_report(form: &HashMap<String, String>) -> Option<SpamReport> {
    let score = form
        .get("X-Mailgun-Spam-Score")
        .or_else(|| form.get("x-mailgun-spam-score"))
        .and_then(|s| s.parse::<f64>().ok());
    let verdict = form
        .get("X-Mailgun-Sflag")
        .or_else(|| form.get("x-mailgun-sflag"))
        .cloned();
    if score.is_none() && verdict.is_none() {
        return None;
    }
    Some(SpamReport { score, verdict })
}

/// Metadata-only attachment stubs for URL-encoded Mailgun deliveries, which
/// carry only `attachment-count` / `attachment-{n}` fields (no bytes).
fn mailgun_attachment_stubs(form: &HashMap<String, String>) -> Vec<Attachment> {
    let attachment_count: usize = form
        .get("attachment-count")
        .and_then(|s| s.parse().ok())
        .unwrap_or(0)
        .min(100);
    (1..=attachment_count)
        .filter_map(|i| form.get(&format!("attachment-{i}")))
        .map(|name| Attachment {
            filename: Some(name.clone()),
            content_type: "application/octet-stream".to_string(),
            data: Bytes::new(),
        })
        .collect()
}

fn parse_mailgun_headers(json: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    if json.is_empty() {
        return map;
    }
    if let Ok(serde_json::Value::Array(arr)) = serde_json::from_str(json) {
        for item in arr {
            if let serde_json::Value::Array(pair) = item
                && pair.len() == 2
                && let (Some(name), Some(value)) = (
                    pair.first().and_then(serde_json::Value::as_str),
                    pair.get(1).and_then(serde_json::Value::as_str),
                )
            {
                map.insert(name.to_ascii_lowercase(), value.to_string());
            }
        }
    }
    map
}

/// Decode an SES-via-SNS body and parse it with [`parse_ses_value`].
///
/// Tests and the fuzz seam call this. The route decodes the body itself.
#[cfg(any(test, fuzzing))]
pub(crate) fn parse_ses(body: &Bytes) -> Result<SnsParseResult, StatusCode> {
    let json: serde_json::Value =
        serde_json::from_slice(body).map_err(|_| StatusCode::BAD_REQUEST)?;
    parse_ses_value(&json)
}

/// Parse an SES-via-SNS notification that is already decoded as JSON.
///
/// Handles `SubscriptionConfirmation` and `Notification` (extracts the raw
/// email from the `Message` field). The `Type` field is read from the JSON
/// body, not from the HTTP header.
///
/// The route decodes the body once and passes the same value to the signature
/// check and to this function, so the two can never read different content.
fn parse_ses_value(json: &serde_json::Value) -> Result<SnsParseResult, StatusCode> {
    let msg_type = json.get("Type").and_then(|t| t.as_str()).unwrap_or("");

    match msg_type {
        "SubscriptionConfirmation" => {
            let url = json
                .get("SubscribeURL")
                .and_then(|u| u.as_str())
                .unwrap_or("");
            tracing::info!(
                subscribe_url = %url,
                "inbound_mail.ses: SNS SubscriptionConfirmation received — confirming automatically"
            );
            Ok(SnsParseResult::SubscriptionConfirmation {
                url: url.to_string(),
            })
        }
        "Notification" => {
            let message = json.get("Message").and_then(|m| m.as_str()).unwrap_or("");
            // The SNS Message may be (a) a plain base64-encoded RFC 5322 email,
            // (b) a raw RFC 5322 string, or (c) a JSON object with a "content"
            // field containing the base64-encoded email (SES default action format).
            let (raw, envelope_to) = match serde_json::from_str::<serde_json::Value>(message) {
                Err(_) => {
                    let bytes = base64::engine::general_purpose::STANDARD
                        .decode(message)
                        .unwrap_or_else(|_| message.as_bytes().to_vec());
                    (bytes, Vec::new())
                }
                Ok(msg_json) => {
                    let content = msg_json
                        .get("content")
                        .and_then(|c| c.as_str())
                        .ok_or(StatusCode::UNPROCESSABLE_ENTITY)?;
                    let bytes = base64::engine::general_purpose::STANDARD
                        .decode(content)
                        .unwrap_or_else(|_| content.as_bytes().to_vec());
                    // Preserve SES envelope recipients (mail.destination) for Bcc/alias routing.
                    let envelope_to: Vec<String> = msg_json
                        .get("mail")
                        .and_then(|m| m.get("destination"))
                        .and_then(|d| d.as_array())
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|v| v.as_str().map(str::to_owned))
                                .collect()
                        })
                        .unwrap_or_default();
                    (bytes, envelope_to)
                }
            };
            let mut email = parse_rfc5322(Bytes::from(raw));
            // Merge envelope recipients missing from `To`. Compare case-insensitively but keep
            // the original casing, which plus-address token extraction needs.
            for addr in envelope_to {
                let addr_lower = addr.to_ascii_lowercase();
                if !email
                    .to
                    .iter()
                    .any(|t| t.to_ascii_lowercase() == addr_lower)
                {
                    email.to.push(addr);
                }
            }
            Ok(SnsParseResult::Email(Box::new(email)))
        }
        _ => {
            tracing::warn!(msg_type, "inbound_mail.ses: unknown SNS message type");
            Err(StatusCode::BAD_REQUEST)
        }
    }
}

/// Possible outcomes of parsing an SNS notification body.
#[derive(Debug)]
pub(crate) enum SnsParseResult {
    SubscriptionConfirmation { url: String },
    Email(Box<InboundEmail>),
}

/// Parse and optionally authenticate a generic RFC 5322 raw-body POST.
///
/// When `signing_key` is `Some`, the handler verifies
/// `X-Inbound-Signature: HMAC-SHA256(key, body)` before parsing.
pub(crate) fn parse_generic(
    raw_body: Bytes,
    signing_key: Option<&str>,
    headers: &HeaderMap,
) -> Result<InboundEmail, StatusCode> {
    if let Some(key) = signing_key {
        if key.is_empty() {
            tracing::error!("inbound_mail.generic: signing key is empty; rejecting request");
            return Err(StatusCode::INTERNAL_SERVER_ERROR);
        }
        let provided = headers
            .get("x-inbound-signature")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let expected = crate::security::config::hmac_sha256_hex(key.as_bytes(), &raw_body);
        if !subtle_eq(expected.as_bytes(), provided.as_bytes()) {
            tracing::warn!("inbound_mail.generic: invalid signature — request rejected");
            return Err(StatusCode::UNAUTHORIZED);
        }
    }
    Ok(parse_rfc5322(raw_body))
}

// ── Fuzzing seams ───────────────────────────────────────────────────────────
// `#[cfg(fuzzing)]` wrappers exposing the parsers to the `fuzz/` crate. Compiled out of
// normal builds. See `fuzz/fuzz_targets/body.rs`.

/// Fuzzing seam: parse an SES-via-SNS notification body.
#[cfg(fuzzing)]
pub fn __fuzz_parse_ses(body: &[u8]) {
    let _ = parse_ses(&Bytes::copy_from_slice(body));
}

/// Fuzzing seam: parse a generic RFC 5322 / MIME raw body (no signature check),
/// exercising `parse_rfc5322` including its multi-part MIME handling.
#[cfg(fuzzing)]
pub fn __fuzz_parse_generic(body: &[u8]) {
    let _ = parse_generic(Bytes::copy_from_slice(body), None, &HeaderMap::new());
}

/// Fuzzing seam: parse an RFC 5322 address list.
#[cfg(fuzzing)]
pub fn __fuzz_parse_address_list(value: &str) {
    let _ = parse_address_list(value);
}

/// Fuzzing seam: parse a Mailgun `multipart/form-data` webhook body, exercising
/// the boundary splitter and the quote-aware `Content-Disposition` parser.
#[cfg(fuzzing)]
pub fn __fuzz_parse_mailgun_form_data(body: &[u8], content_type: &str) {
    let _ = parse_mailgun_form_data(body, content_type);
}

/// Minimal RFC 5322 parser.
///
/// Handles folded headers, plain-text and HTML bodies, and `multipart/*` bodies
/// (nested up to [`MAX_MIME_DEPTH`] levels — see [`extract_multipart_bodies`]).
fn parse_rfc5322(raw: Bytes) -> InboundEmail {
    // Split at the byte level so body bytes are preserved exactly for binary attachments.
    let (header_bytes, body_bytes): (&[u8], &[u8]) =
        split_mime_headers(raw.as_ref()).unwrap_or_else(|| (raw.as_ref(), &[]));
    let header_block = String::from_utf8_lossy(header_bytes);

    let ParsedHeaders {
        from,
        to,
        cc,
        subject,
        headers: parsed_headers,
    } = parse_header_block(&header_block);

    let content_type = parsed_headers
        .get("content-type")
        .cloned()
        .unwrap_or_default();
    let cte = parsed_headers
        .get("content-transfer-encoding")
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    // The MIME type matches case-insensitively (RFC 2045 §5), but boundary extraction gets
    // the original value: the boundary parameter is case-sensitive.
    let ct_lower = content_type.to_ascii_lowercase();
    let (text_body, html_body, attachments) = if body_bytes.iter().all(u8::is_ascii_whitespace) {
        (None, None, Vec::new())
    } else if ct_lower.starts_with("multipart/") {
        // Pass raw bytes so binary attachment parts are not corrupted.
        extract_multipart_bodies(body_bytes, &content_type)
    } else {
        extract_single_part_body(
            body_bytes,
            &ct_lower,
            &cte,
            parsed_headers
                .get("content-disposition")
                .map(String::as_str),
        )
    };

    InboundEmail {
        from,
        to,
        cc,
        subject,
        text_body,
        html_body,
        headers: parsed_headers,
        attachments,
        spam_report: None,
        raw,
        plus_token: None,
        is_bounce: false,
        bounced_address: None,
        complained_address: None,
    }
}

/// The distinguished RFC 5322 headers plus the full header map.
struct ParsedHeaders {
    from: String,
    to: Vec<String>,
    cc: Vec<String>,
    subject: String,
    headers: HashMap<String, String>,
}

/// Parse an RFC 5322 header block, joining folded continuation lines.
fn parse_header_block(header_block: &str) -> ParsedHeaders {
    let mut parsed = ParsedHeaders {
        from: String::new(),
        to: Vec::new(),
        cc: Vec::new(),
        subject: String::new(),
        headers: HashMap::new(),
    };
    let mut cur_name = String::new();
    let mut cur_value = String::new();

    for line in header_block.lines() {
        if line.starts_with(' ') || line.starts_with('\t') {
            cur_value.push(' ');
            cur_value.push_str(line.trim());
        } else if let Some((name, value)) = line.split_once(':') {
            if !cur_name.is_empty() {
                apply_header(&mut parsed, &cur_name, &cur_value);
            }
            cur_name = name.trim().to_ascii_lowercase();
            cur_value = value.trim().to_string();
        }
    }
    if !cur_name.is_empty() {
        apply_header(&mut parsed, &cur_name, &cur_value);
    }
    parsed
}

/// Classify a non-`multipart` body as an attachment, an HTML body, or text.
fn extract_single_part_body(
    body_bytes: &[u8],
    ct_lower: &str,
    cte: &str,
    disposition: Option<&str>,
) -> (Option<String>, Option<String>, Vec<Attachment>) {
    let disposition_lower = disposition.unwrap_or_default().to_ascii_lowercase();
    let is_attachment = disposition_lower.starts_with("attachment")
        || (!ct_lower.is_empty()
            && !ct_lower.starts_with("text/")
            && !ct_lower.starts_with("message/"));

    if is_attachment {
        let filename = disposition.and_then(|d| mime_param(d, "filename"));
        let content_type = mime_type_only(ct_lower, "application/octet-stream");
        return (
            None,
            None,
            vec![Attachment {
                filename,
                content_type,
                data: decode_part_bytes(body_bytes, cte),
            }],
        );
    }

    let body_str = String::from_utf8_lossy(body_bytes).into_owned();
    let decoded = decode_transfer_encoding(&body_str, cte);
    if ct_lower.contains("text/html") {
        (None, Some(decoded), Vec::new())
    } else {
        (Some(decoded), None, Vec::new())
    }
}

/// The bare `type/subtype` of a `Content-Type` value, without its parameters.
fn mime_type_only(content_type: &str, fallback: &str) -> String {
    content_type
        .split(';')
        .next()
        .map_or(fallback, str::trim)
        .to_string()
}

/// Decode a MIME part body to raw bytes per its `Content-Transfer-Encoding`.
///
/// Unlike [`decode_transfer_encoding`] this never round-trips through `String`,
/// so binary attachments survive byte-exactly.
fn decode_part_bytes(body: &[u8], cte: &str) -> Bytes {
    match cte {
        "base64" => {
            // base64 is ASCII, so the lossy string round-trip cannot corrupt it.
            let stripped: String = String::from_utf8_lossy(body)
                .chars()
                .filter(|c| !c.is_ascii_whitespace())
                .collect();
            base64::engine::general_purpose::STANDARD
                .decode(stripped.as_bytes())
                .map_or_else(|_| Bytes::copy_from_slice(body), Bytes::from)
        }
        "quoted-printable" => Bytes::from(decode_quoted_printable_bytes(body)),
        _ => Bytes::copy_from_slice(body),
    }
}

/// Decode a MIME part body according to its `Content-Transfer-Encoding` header.
///
/// Handles `base64` and `quoted-printable`; passes everything else through unchanged.
fn decode_transfer_encoding(body: &str, cte: &str) -> String {
    match cte.trim() {
        "base64" => {
            let stripped: String = body.chars().filter(|c| !c.is_ascii_whitespace()).collect();
            base64::engine::general_purpose::STANDARD
                .decode(stripped.as_bytes())
                .ok()
                .and_then(|b| String::from_utf8(b).ok())
                .unwrap_or_else(|| body.to_string())
        }
        "quoted-printable" => decode_quoted_printable(body),
        _ => body.to_string(),
    }
}

/// Decode quoted-printable bytes per RFC 2045, returning the raw decoded bytes.
///
/// This is the canonical implementation used by both text and binary paths.
/// For text bodies the caller can convert to `String`; for binary attachment
/// bodies the `Vec<u8>` is used directly so no UTF-8 lossy replacement occurs.
fn decode_quoted_printable_bytes(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    let mut rest = input;
    while let Some((&first, tail)) = rest.split_first() {
        if first != b'=' {
            out.push(first);
            rest = tail;
        } else if let [b'\r', b'\n', more @ ..] = tail {
            rest = more; // soft line break `=\r\n`
        } else if let [b'\r' | b'\n', more @ ..] = tail {
            rest = more; // soft line break `=\n`, or a lone `=\r`
        } else if let [hi, lo, more @ ..] = tail
            && let Some(byte) = hex_pair_to_byte(*hi, *lo)
        {
            out.push(byte);
            rest = more;
        } else {
            // Literal `=`: at end of input, or not followed by two hex digits.
            out.push(b'=');
            rest = tail;
        }
    }
    out
}

/// Value of one ASCII hex digit (`0..=15`), or `None` if `b` is not hex.
fn hex_nibble(b: u8) -> Option<u8> {
    u8::try_from(char::from(b).to_digit(16)?).ok()
}

/// Combine two ASCII hex digits into the byte they encode.
fn hex_pair_to_byte(hi: u8, lo: u8) -> Option<u8> {
    // `hi` is at most 15, so the multiply and add can never overflow.
    hex_nibble(hi)?
        .checked_mul(16)?
        .checked_add(hex_nibble(lo)?)
}

/// Decode a quoted-printable encoded string per RFC 2045.
///
/// For text bodies only — the result is a `String` so non-UTF-8 bytes in the
/// decoded stream are replaced with `U+FFFD`.  Binary attachment paths should
/// use [`decode_quoted_printable_bytes`] to avoid that replacement.
fn decode_quoted_printable(input: &str) -> String {
    let out = decode_quoted_printable_bytes(input.as_bytes());
    String::from_utf8(out).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

/// Extract a named parameter from a semicolon-separated MIME header value,
/// correctly handling quoted strings so that a semicolon inside a quoted
/// filename (e.g. `filename="Q1;final.pdf"`) is not treated as a separator.
fn mime_param(header_val: &str, name: &str) -> Option<String> {
    // Scan `char`s, not bytes: a byte-wise `b as char` cast Latin-1-decodes UTF-8 input,
    // turning `café.pdf` into `cafÃ©.pdf` (#1611).
    let mut chars = header_val.chars().peekable();
    loop {
        while chars.next_if(|&c| matches!(c, ';' | ' ' | '\t')).is_some() {}
        chars.peek()?; // end of input — no such parameter

        let mut key = String::new();
        let mut has_value = false;
        for c in chars.by_ref() {
            match c {
                '=' => {
                    has_value = true;
                    break;
                }
                ';' => break,
                _ => key.push(c),
            }
        }
        if !has_value {
            continue; // valueless parameter, or end of input
        }

        while chars.next_if(|&c| matches!(c, ' ' | '\t')).is_some() {}
        let &lead = chars.peek()?; // a trailing `=` at end of input yields nothing

        let val = if lead == '"' {
            chars.next(); // opening quote
            let mut val = String::new();
            // A `;` inside the quotes is part of the value, not a separator.
            while let Some(c) = chars.next() {
                match c {
                    '"' => break,
                    // A trailing backslash with nothing after it is literal.
                    '\\' => val.push(chars.next().unwrap_or('\\')),
                    _ => val.push(c),
                }
            }
            val
        } else {
            let mut val = String::new();
            // Leave the `;` in place; the next iteration skips it.
            while let Some(&c) = chars.peek() {
                if c == ';' {
                    break;
                }
                val.push(c);
                chars.next();
            }
            val.trim().to_string()
        };

        if key.trim().eq_ignore_ascii_case(name) {
            return Some(val);
        }
    }
}

/// The longest MIME boundary RFC 2046 §5.1.1 permits.
const MAX_BOUNDARY_LEN: usize = 70;

/// Maximum `multipart/*` nesting depth recursed into by
/// [`extract_multipart_bodies`]. The guard is `depth < MAX_MIME_DEPTH` with the
/// top-level body at `depth == 0`, so containers at depths `0..=16` are parsed
/// (17 `multipart/*` levels in total) and anything nested deeper is kept
/// verbatim as an opaque attachment rather than being parsed — or dropped.
///
/// Each level of nesting costs one stack frame but only ~55 bytes of request
/// body, so without a cap an unauthenticated POST under the route's 50 MB
/// `DefaultBodyLimit` could recurse deep enough to overflow the stack and abort
/// the process (issue #1611).
const MAX_MIME_DEPTH: usize = 16;

/// Extract the MIME boundary parameter from a `Content-Type` header value.
///
/// Returns `None` for a boundary that RFC 2046 §5.1.1 does not permit — empty,
/// all-whitespace or trailing-whitespace (the final byte must be
/// `bcharsnospace`), or longer than 70 characters — so the caller falls back to
/// its single-part path instead of scanning the body for a delimiter that
/// cannot be legitimate.
///
/// Only the **first** `boundary` parameter is considered, matching every
/// conformant parser. Validating the first and stopping (rather than skipping a
/// rejected first `boundary` to find a later acceptable one) prevents a
/// content-smuggling differential where an upstream scanner and Autumn split the
/// same message on different delimiters.
fn extract_boundary(content_type: &str) -> Option<String> {
    let first_boundary = content_type.split(';').skip(1).find_map(|part| {
        let (key, val) = part.trim().split_once('=')?;
        key.trim()
            .eq_ignore_ascii_case("boundary")
            .then(|| val.trim().trim_matches('"'))
    })?;
    if first_boundary.is_empty()
        || first_boundary.len() > MAX_BOUNDARY_LEN
        || first_boundary.ends_with([' ', '\t'])
    {
        return None;
    }
    Some(first_boundary.to_string())
}

/// Split a MIME multipart body and return `(text/plain, text/html, attachments)`.
///
/// Accepts raw bytes so non-base64 attachment parts are stored without UTF-8
/// round-trip corruption. Recurses into nested `multipart/*` parts.
fn extract_multipart_bodies(
    body: &[u8],
    content_type: &str,
) -> (Option<String>, Option<String>, Vec<Attachment>) {
    extract_multipart_bodies_at(body, content_type, 0)
}

/// [`extract_multipart_bodies`] at nesting `depth`; see [`MAX_MIME_DEPTH`].
fn extract_multipart_bodies_at(
    body: &[u8],
    content_type: &str,
    depth: usize,
) -> (Option<String>, Option<String>, Vec<Attachment>) {
    let Some(boundary) = extract_boundary(content_type) else {
        return (
            Some(String::from_utf8_lossy(body).into_owned()),
            None,
            Vec::new(),
        );
    };
    let delimiter = format!("--{boundary}");
    let mut text_body: Option<String> = None;
    let mut html_body: Option<String> = None;
    let mut attachments: Vec<Attachment> = Vec::new();
    // Warn once per level, not once per part: a crafted body with many sibling `multipart/*`
    // parts at the cap would otherwise flood the log from an unauthenticated endpoint (#1611).
    let mut depth_cap_warned = false;

    // The first segment is the preamble (everything before the opening boundary).
    for part in split_mime_parts(body, delimiter.as_bytes())
        .into_iter()
        .skip(1)
    {
        // End-boundary remainder starts with `--`; blank/whitespace-only parts are noise.
        if part.starts_with(b"--") || part.iter().all(|b| b.is_ascii_whitespace() || *b == b'-') {
            continue;
        }
        // Strip leading CRLF/LF (the newline after the boundary marker line).
        let part = part
            .strip_prefix(b"\r\n")
            .or_else(|| part.strip_prefix(b"\n"))
            .unwrap_or(part);
        // Strip trailing CRLF/LF (the line ending before the next boundary).
        let part = part
            .strip_suffix(b"\r\n")
            .or_else(|| part.strip_suffix(b"\n"))
            .unwrap_or(part);

        // Without a blank-line separator the part has no headers: all of it is the body, and
        // the RFC 2045 §5.2 defaults apply.
        let (part_header_bytes, part_body_bytes) = split_mime_headers(part).unwrap_or((&[], part));
        let part_headers = unfold_mime_headers(&String::from_utf8_lossy(part_header_bytes));

        // Per RFC 2045 §5.2, a missing Content-Type defaults to text/plain.
        let part_ct_orig = header_line_value(&part_headers, "content-type").unwrap_or("text/plain");
        let part_ct_lower = part_ct_orig.to_ascii_lowercase();
        let part_cte = header_line_value(&part_headers, "content-transfer-encoding")
            .unwrap_or_default()
            .to_ascii_lowercase();
        // Keep the original case: parameter values such as `filename` are case-sensitive.
        let disposition = header_line_value(&part_headers, "content-disposition").unwrap_or("");
        let is_attachment = disposition.to_ascii_lowercase().starts_with("attachment")
            || mime_param(disposition, "filename").is_some();

        // A nested `multipart/*` past the depth cap is not dropped: it falls through to the
        // attachment arm below and is kept verbatim.
        if part_ct_lower.starts_with("multipart/") && depth < MAX_MIME_DEPTH {
            let (nested_text, nested_html, nested_atts) =
                extract_multipart_bodies_at(part_body_bytes, part_ct_orig, depth.saturating_add(1));
            if text_body.is_none() {
                text_body = nested_text;
            }
            if html_body.is_none() {
                html_body = nested_html;
            }
            attachments.extend(nested_atts);
        } else if !is_attachment && part_ct_lower.starts_with("text/plain") && text_body.is_none() {
            let s = String::from_utf8_lossy(part_body_bytes).into_owned();
            text_body = Some(decode_transfer_encoding(&s, &part_cte));
        } else if !is_attachment && part_ct_lower.starts_with("text/html") && html_body.is_none() {
            let s = String::from_utf8_lossy(part_body_bytes).into_owned();
            html_body = Some(decode_transfer_encoding(&s, &part_cte));
        } else if is_attachment || !part_ct_lower.starts_with("text/") {
            if part_ct_lower.starts_with("multipart/") && !depth_cap_warned {
                depth_cap_warned = true;
                tracing::warn!(
                    max_depth = MAX_MIME_DEPTH,
                    "inbound_mail: MIME nesting depth cap reached; \
                     keeping the remaining subtree(s) at this level as opaque attachments"
                );
            }
            attachments.push(Attachment {
                filename: mime_param(disposition, "filename"),
                content_type: mime_type_only(&part_ct_lower, "application/octet-stream"),
                data: decode_part_bytes(part_body_bytes, &part_cte),
            });
        }
    }
    (text_body, html_body, attachments)
}

/// Decode RFC 2047 encoded words (`=?charset?B/Q?text?=`) in a header value.
///
/// Adjacent encoded words separated only by whitespace are joined without the whitespace
/// per RFC 2047 §6.2.
fn decode_rfc2047(value: &str) -> String {
    if !value.contains("=?") {
        return value.to_string();
    }
    let mut result = String::with_capacity(value.len());
    let mut rest = value;
    let mut last_was_encoded = false;
    // Each iteration consumes one `=?charset?encoding?text?=` word. A word truncated at any
    // of its three `?` separators is emitted verbatim and ends the scan.
    while let Some((before, after_intro)) = rest.split_once("=?") {
        // If the gap between encoded words is only whitespace, swallow it.
        if !(last_was_encoded && before.chars().all(|c| c == ' ' || c == '\t')) {
            result.push_str(before);
        }
        let Some((charset, after_charset)) = after_intro.split_once('?') else {
            result.push_str("=?");
            result.push_str(after_intro);
            return result;
        };
        let Some((encoding, after_encoding)) = after_charset.split_once('?') else {
            result.push_str("=?");
            result.push_str(charset);
            result.push('?');
            result.push_str(after_charset);
            return result;
        };
        let Some((encoded_text, after_word)) = after_encoding.split_once("?=") else {
            result.push_str("=?");
            result.push_str(charset);
            result.push('?');
            result.push_str(encoding);
            result.push('?');
            result.push_str(after_encoding);
            return result;
        };
        rest = after_word;
        result.push_str(&decode_encoded_word(charset, encoding, encoded_text));
        last_was_encoded = true;
    }
    result.push_str(rest);
    result
}

/// Decode the payload of one RFC 2047 encoded word.
///
/// Falls back to the undecoded text for an unknown encoding, undecodable
/// base64, or bytes that do not map to a `String` under `charset`.
fn decode_encoded_word(charset: &str, encoding: &str, encoded_text: &str) -> String {
    let decoded_bytes: Option<Vec<u8>> = match encoding.to_ascii_uppercase().as_str() {
        "B" => {
            let stripped: String = encoded_text
                .chars()
                .filter(|c| !c.is_ascii_whitespace())
                .collect();
            base64::engine::general_purpose::STANDARD
                .decode(stripped.as_bytes())
                .ok()
        }
        "Q" => Some(decode_rfc2047_q(encoded_text.as_bytes())),
        _ => None,
    };
    decoded_bytes
        .and_then(|b| rfc2047_bytes_to_string(b, charset))
        .unwrap_or_else(|| encoded_text.to_string())
}

/// Decode RFC 2047 Q-encoding (header variant): `_` → space, `=XX` → byte.
fn decode_rfc2047_q(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    let mut rest = input;
    while let Some((&first, tail)) = rest.split_first() {
        if first == b'_' {
            out.push(b' ');
            rest = tail;
        } else if first == b'='
            && let [hi, lo, more @ ..] = tail
            && let Some(byte) = hex_pair_to_byte(*hi, *lo)
        {
            out.push(byte);
            rest = more;
        } else {
            out.push(first);
            rest = tail;
        }
    }
    out
}

/// Convert a decoded byte sequence to a String given its RFC 2047 charset label.
fn rfc2047_bytes_to_string(bytes: Vec<u8>, charset: &str) -> Option<String> {
    match charset.to_ascii_lowercase().as_str() {
        "iso-8859-1" | "latin-1" | "iso8859-1" => {
            Some(bytes.iter().copied().map(char::from).collect())
        }
        // utf-8 / us-ascii / ascii — and anything unrecognised, which is assumed UTF-8.
        _ => String::from_utf8(bytes).ok(),
    }
}

fn apply_header(parsed: &mut ParsedHeaders, name: &str, value: &str) {
    parsed.headers.insert(name.to_string(), value.to_string());
    match name {
        "from" => parsed.from = value.to_string(),
        "to" => parsed.to = parse_address_list(value),
        "cc" => parsed.cc = parse_address_list(value),
        "subject" => parsed.subject = decode_rfc2047(value),
        _ => {}
    }
}

// ── Axum route construction ───────────────────────────────────────────────────

/// URL-decode a `application/x-www-form-urlencoded` body.
fn url_decode_form(body: &[u8]) -> HashMap<String, String> {
    let s = String::from_utf8_lossy(body);
    serde_urlencoded::from_str(&s).unwrap_or_default()
}

/// Find the first occurrence of `needle` in `haystack`, returning the start offset.
fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Split `hay` at the first occurrence of `needle`, dropping the needle itself.
fn split_at_needle<'a>(hay: &'a [u8], needle: &[u8]) -> Option<(&'a [u8], &'a [u8])> {
    let p = find_subslice(hay, needle)?;
    Some((hay.get(..p)?, hay.get(p.checked_add(needle.len())?..)?))
}

/// Split a MIME entity into `(header block, body)` at the first blank line,
/// accepting both CRLF and bare-LF line endings. `None` when there is no
/// blank-line separator at all.
fn split_mime_headers(entity: &[u8]) -> Option<(&[u8], &[u8])> {
    split_at_needle(entity, b"\r\n\r\n").or_else(|| split_at_needle(entity, b"\n\n"))
}

/// Look up a header value by name in an unfolded header block.
///
/// Names are compared case-insensitively (RFC 5322 §2.2); the value keeps its
/// original casing because MIME parameter values are case-sensitive.
fn header_line_value<'a>(headers: &'a str, name: &str) -> Option<&'a str> {
    headers.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        key.eq_ignore_ascii_case(name).then(|| value.trim())
    })
}

/// RFC 2046 §5.1.1: the byte right after a boundary delimiter must be CRLF, LF,
/// `-` (closing delimiter), SP, HT, or end-of-input — never an arbitrary
/// character such as a digit. Rejecting anything else stops a boundary-prefix
/// false match (`--abc` inside `--abc123`) from splitting a part.
const fn is_boundary_terminator(b: Option<&u8>) -> bool {
    matches!(b, None | Some(b'\r' | b'\n' | b'-' | b' ' | b'\t'))
}

/// Split `body` on every RFC 2046-valid occurrence of `delim`.
///
/// A delimiter counts only when it starts a line *and* is followed by a valid
/// terminator. The segment start is tracked independently of the search cursor,
/// so skipping past a false match never discards content. The first segment is
/// the preamble that precedes the opening delimiter.
fn split_mime_parts<'a>(body: &'a [u8], delim: &[u8]) -> Vec<&'a [u8]> {
    if delim.is_empty() {
        return vec![body];
    }
    let mut parts: Vec<&[u8]> = Vec::new();
    let mut seg_start = 0usize;
    let mut pos = 0usize;
    loop {
        let Some(rel) = find_subslice(body.get(pos..).unwrap_or_default(), delim) else {
            parts.extend(body.get(seg_start..));
            break;
        };
        let abs = pos.saturating_add(rel);
        let at_line_start = abs
            .checked_sub(1)
            .is_none_or(|prev| body.get(prev) == Some(&b'\n'));
        let after = abs.saturating_add(delim.len());
        if !at_line_start || !is_boundary_terminator(body.get(after)) {
            // False match — advance the cursor only, keeping `seg_start` put.
            pos = abs.saturating_add(1);
            continue;
        }
        parts.extend(body.get(seg_start..abs));
        seg_start = after;
        pos = after;
    }
    parts
}

/// Offset of the first occurrence of `delim` in `body` that is followed by a
/// valid MIME terminator (see [`is_boundary_terminator`]).
fn find_valid_delim(body: &[u8], delim: &[u8]) -> Option<usize> {
    let mut pos = 0usize;
    loop {
        let rel = find_subslice(body.get(pos..).unwrap_or_default(), delim)?;
        let abs = pos.saturating_add(rel);
        if is_boundary_terminator(body.get(abs.saturating_add(delim.len()))) {
            return Some(abs);
        }
        pos = abs.saturating_add(1);
    }
}

/// Unfold RFC 2822 §2.2.3 header folding.
///
/// A CRLF (or bare LF) immediately before a whitespace character is a fold
/// point; the line ending is dropped so the header reads as one logical line.
fn unfold_mime_headers(s: &str) -> String {
    s.replace("\r\n ", " ")
        .replace("\r\n\t", "\t")
        .replace("\n ", " ")
        .replace("\n\t", "\t")
}

/// Find the first part-end delimiter (`crlf_delim` preferred over `lf_delim`)
/// whose immediately following byte is a valid MIME terminator.
fn find_part_end(body: &[u8], crlf_delim: &[u8], lf_delim: &[u8]) -> Option<usize> {
    find_valid_delim(body, crlf_delim).or_else(|| find_valid_delim(body, lf_delim))
}

/// Parse a `multipart/form-data` Mailgun webhook body into a field map and attachment list.
///
/// Operates at the byte level so binary file parts are not corrupted by lossy UTF-8 conversion.
fn parse_mailgun_form_data(
    body: &[u8],
    content_type: &str,
) -> (HashMap<String, String>, Vec<Attachment>) {
    let Some(boundary) = extract_boundary(content_type) else {
        // The caller then fails signature verification on the empty field map and answers
        // 401. Log the real cause so it does not look like a signing-key problem.
        tracing::warn!(
            %content_type,
            "inbound_mail.mailgun: multipart/form-data boundary is missing, empty, or over 70 \
             chars (RFC 2046 §5.1.1); body not parsed"
        );
        return (HashMap::new(), Vec::new());
    };
    let delim_bytes = format!("--{boundary}").into_bytes();
    let crlf_delim_bytes = format!("\r\n--{boundary}").into_bytes();
    let lf_delim_bytes = format!("\n--{boundary}").into_bytes();

    let mut map = HashMap::new();
    let mut file_parts: Vec<Attachment> = Vec::new();
    let mut search_from = 0_usize;

    while let Some(rel) = find_subslice(body.get(search_from..).unwrap_or_default(), &delim_bytes) {
        let abs = search_from.saturating_add(rel);
        let after_delim = abs.saturating_add(delim_bytes.len());

        // RFC 2046 §5.1.1: a boundary must start a line and be followed by a
        // valid terminator byte. Anything else is a false match — skip it.
        let at_line_start = abs
            .checked_sub(1)
            .is_none_or(|prev| body.get(prev) == Some(&b'\n'));
        if !at_line_start || !is_boundary_terminator(body.get(after_delim)) {
            search_from = abs.saturating_add(1);
            continue;
        }

        let after = body.get(after_delim..).unwrap_or_default();
        // "--{boundary}--" is the final delimiter — stop.
        if after.starts_with(b"--") {
            break;
        }

        let part_start = if after.starts_with(b"\r\n") {
            after_delim.saturating_add(2)
        } else if after.starts_with(b"\n") {
            after_delim.saturating_add(1)
        } else {
            after_delim
        };

        // `find_part_end` checks the terminator byte, so "\r\n--abc123" does not end a part
        // whose boundary is "abc".
        let part_end = find_part_end(
            body.get(part_start..).unwrap_or_default(),
            &crlf_delim_bytes,
            &lf_delim_bytes,
        )
        .map_or(body.len(), |p| part_start.saturating_add(p));

        search_from = part_end;
        let part = body.get(part_start..part_end).unwrap_or_default();

        // A part with no blank-line separator has no body; skip it entirely.
        let Some((headers_bytes, body_bytes)) = split_mime_headers(part) else {
            continue;
        };
        match mailgun_form_part(headers_bytes, body_bytes) {
            Some(MailgunFormPart::File(attachment)) => file_parts.push(attachment),
            Some(MailgunFormPart::Field { name, value }) => {
                map.insert(name, value);
            }
            None => {}
        }
    }
    (map, file_parts)
}

/// One decoded `multipart/form-data` part: either a text field or a file.
enum MailgunFormPart {
    Field { name: String, value: String },
    File(Attachment),
}

/// Decode one `multipart/form-data` part. `None` when the part carries no
/// `name` parameter, which every Mailgun form field and file part has.
fn mailgun_form_part(headers_bytes: &[u8], body_bytes: &[u8]) -> Option<MailgunFormPart> {
    // Headers are ASCII, so lossy conversion is safe. Unfold so a folded
    // Content-Disposition reads as one line.
    let headers_str = unfold_mime_headers(&String::from_utf8_lossy(headers_bytes));

    // Not lowercased: parameter values are case-sensitive (RFC 2183 §2). `mime_param`
    // matches keys case-insensitively.
    let disposition = header_line_value(&headers_str, "content-disposition").unwrap_or("");
    let name = mime_param(disposition, "name")?;

    let Some(filename) = mime_param(disposition, "filename") else {
        // Do not trim trailing newlines: the boundary split already excludes the line ending
        // before the delimiter, so what remains is field content.
        return Some(MailgunFormPart::Field {
            name,
            value: String::from_utf8_lossy(body_bytes).into_owned(),
        });
    };

    let content_type = header_line_value(&headers_str, "content-type").map_or_else(
        || "application/octet-stream".to_string(),
        |v| mime_type_only(v, "application/octet-stream").to_ascii_lowercase(),
    );
    let cte = header_line_value(&headers_str, "content-transfer-encoding")
        .unwrap_or_default()
        .to_ascii_lowercase();
    // Only base64 is decoded; any other encoding, including 8-bit binary, is copied
    // byte-for-byte.
    let data = if cte == "base64" {
        decode_part_bytes(body_bytes, "base64")
    } else {
        Bytes::copy_from_slice(body_bytes)
    };
    Some(MailgunFormPart::File(Attachment {
        filename: Some(filename),
        content_type,
        data,
    }))
}

/// Decode a Mailgun webhook body, supporting both `application/x-www-form-urlencoded`
/// and `multipart/form-data` content types.
fn decode_mailgun_body(
    body: &[u8],
    content_type: &str,
) -> (HashMap<String, String>, Vec<Attachment>) {
    if crate::media_type::is_media_type(content_type, "multipart/form-data") {
        parse_mailgun_form_data(body, content_type)
    } else {
        (url_decode_form(body), Vec::new())
    }
}

/// Build all Axum routes for the router's configured endpoints.
///
/// Called by `AppBuilder::run()` and `TestApp::build()`.
pub(crate) fn build_routes(
    router: &Arc<InboundMailRouter>,
) -> Vec<(String, axum::Router<crate::state::AppState>)> {
    router
        .endpoints
        .iter()
        .map(|endpoint| {
            let path = endpoint.path.clone();
            let provider = endpoint.provider;
            let signing_key = endpoint.resolve_signing_key();
            let router_arc = Arc::clone(router);

            // Whether a signing key was *configured* (even if the env var is absent).
            let key_configured =
                endpoint.signing_key.is_some() || endpoint.signing_key_env.is_some();
            let axum_router = match provider {
                InboundMailProvider::Mailgun => build_mailgun_route(&path, signing_key, router_arc),
                InboundMailProvider::Ses => build_ses_route(
                    &path,
                    endpoint.topic_arn.clone(),
                    router.skip_sns_verification,
                    router_arc,
                ),
                InboundMailProvider::Generic => {
                    build_generic_route(&path, signing_key, key_configured, router_arc)
                }
            };
            (path, axum_router)
        })
        .collect()
}

/// The most Mailgun tokens one endpoint keeps at a time.
///
/// A token stays for the 5-minute timestamp window only, so this bounds the
/// accepted rate at about 330 messages a second per endpoint per process.
const MAILGUN_TOKEN_CACHE_CAPACITY: usize = 100_000;

/// The result of [`MailgunTokenCache::claim`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TokenClaim {
    /// The token is new. The caller dispatches the message.
    Claimed,
    /// The token's message was dispatched inside its window.
    Seen,
    /// Another request holds the token and its dispatch has not finished.
    InFlight,
    /// The cache holds `capacity` live tokens. The caller rejects the request.
    Full,
}

/// Signed Mailgun tokens already accepted by one endpoint.
///
/// Mailgun signs `timestamp || token` and not the message. Without this cache, a
/// captured signature carries any body for the whole 5-minute window. A token
/// is kept until its timestamp leaves the window. After that the timestamp
/// check rejects it, so the entry is no longer needed.
///
/// The cache is in memory. Each process of a multi-replica app keeps its own.
#[derive(Debug)]
struct MailgunTokenCache {
    capacity: usize,
    /// Token to its entry.
    seen: std::sync::Mutex<HashMap<String, TokenEntry>>,
}

/// One claimed Mailgun token.
#[derive(Debug, Clone, Copy)]
struct TokenEntry {
    /// The signed timestamp the token came with.
    signed_at: i64,
    /// `true` after its message was dispatched; `false` while dispatch runs.
    done: bool,
}

impl MailgunTokenCache {
    fn new(capacity: usize) -> Self {
        Self {
            capacity,
            seen: std::sync::Mutex::new(HashMap::new()),
        }
    }

    /// Claim `token`, signed at `ts`, at time `now`.
    fn claim(&self, token: &str, ts: i64, now: i64) -> TokenClaim {
        let mut seen = self
            .seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(entry) = seen.get(token) {
            return if entry.done {
                TokenClaim::Seen
            } else {
                TokenClaim::InFlight
            };
        }
        if seen.len() >= self.capacity {
            seen.retain(|_, entry| now.abs_diff(entry.signed_at) <= MAILGUN_WINDOW_SECS);
            if seen.len() >= self.capacity {
                return TokenClaim::Full;
            }
        }
        seen.insert(
            token.to_owned(),
            TokenEntry {
                signed_at: ts,
                done: false,
            },
        );
        TokenClaim::Claimed
    }

    /// Mark `token` as dispatched. A later request with it is [`TokenClaim::Seen`].
    fn complete(&self, token: &str) {
        if let Some(entry) = self
            .seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_mut(token)
        {
            entry.done = true;
        }
    }

    /// Forget `token`, so a retry of a failed delivery is accepted.
    fn release(&self, token: &str) {
        self.seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(token);
    }
}

/// A claimed Mailgun token. Drop releases it unless [`keep`](Self::keep) ran.
///
/// Drop runs also when the request future is cancelled, for example by the
/// request timeout, so a dispatch that did not finish never holds the token.
struct HeldToken {
    cache: Arc<MailgunTokenCache>,
    token: Option<String>,
}

impl HeldToken {
    fn new(cache: Arc<MailgunTokenCache>, token: &str) -> Self {
        Self {
            cache,
            token: Some(token.to_owned()),
        }
    }

    /// Keep the token claimed: the message was dispatched.
    fn keep(mut self) {
        if let Some(token) = self.token.take() {
            self.cache.complete(&token);
        }
    }
}

impl Drop for HeldToken {
    fn drop(&mut self) {
        if let Some(token) = self.token.take() {
            self.cache.release(&token);
        }
    }
}

fn build_mailgun_route(
    path: &str,
    signing_key: Option<String>,
    router: Arc<InboundMailRouter>,
) -> axum::Router<crate::state::AppState> {
    use axum::extract::DefaultBodyLimit;
    use axum::routing::post;

    let seen_tokens = Arc::new(MailgunTokenCache::new(MAILGUN_TOKEN_CACHE_CAPACITY));

    let handler = move |headers: HeaderMap, body: Bytes| {
        let router = Arc::clone(&router);
        let key = signing_key.clone();
        let seen_tokens = Arc::clone(&seen_tokens);
        async move {
            let content_type = headers
                .get(http::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            let (form, file_parts) = decode_mailgun_body(&body, content_type);
            let effective_key = key.as_deref().unwrap_or("");
            let email = match parse_mailgun(&form, effective_key, file_parts) {
                Ok(email) => email,
                Err(status) => return status,
            };

            // The signature covers `timestamp || token` only, not the message. Accept each
            // signed token once, so a captured triple cannot carry a second message.
            let token = form.get("token").map_or("", String::as_str);
            let ts = form
                .get("timestamp")
                .and_then(|t| t.parse::<i64>().ok())
                .unwrap_or_default();
            let now = crate::time::clock_unix_secs(&crate::time::AmbientClock).cast_signed();
            let held = match seen_tokens.claim(token, ts, now) {
                TokenClaim::Claimed => HeldToken::new(Arc::clone(&seen_tokens), token),
                TokenClaim::Seen => {
                    // A provider redelivery of a message already taken, or a replay. Answer
                    // 200 so the provider stops, and dispatch nothing.
                    tracing::warn!(
                        "inbound_mail.mailgun: token already used; message not dispatched"
                    );
                    return StatusCode::OK;
                }
                TokenClaim::InFlight => {
                    // The first request may still fail. Answer a status Mailgun retries.
                    tracing::warn!(
                        "inbound_mail.mailgun: token is in use by a request still in progress"
                    );
                    return StatusCode::CONFLICT;
                }
                TokenClaim::Full => {
                    tracing::error!("inbound_mail.mailgun: token cache is full; request rejected");
                    return StatusCode::SERVICE_UNAVAILABLE;
                }
            };

            // `held` releases the token on drop unless kept. A failed dispatch, a
            // panic, or a cancelled future (request timeout) all let the retry through.
            match router.dispatch(email).await {
                Ok(()) => {
                    held.keep();
                    StatusCode::OK
                }
                Err(e) => {
                    drop(held);
                    tracing::error!(error = %e, "inbound_mail.mailgun: sync dispatch error");
                    StatusCode::INTERNAL_SERVER_ERROR
                }
            }
        }
    };

    axum::Router::new()
        .route(path, post(handler))
        .layer(DefaultBodyLimit::max(50 * 1024 * 1024))
}

fn build_ses_route(
    path: &str,
    topic_arn: Option<String>,
    skip_verification: bool,
    router: Arc<InboundMailRouter>,
) -> axum::Router<crate::state::AppState> {
    use axum::extract::DefaultBodyLimit;
    use axum::routing::post;

    if skip_verification {
        tracing::warn!(
            path = %path,
            "inbound_mail.ses: SNS signature verification is off for this endpoint \
             (dangerously_skip_sns_verification); it accepts unsigned notifications"
        );
    }

    // Without a topic ARN, any AWS account could subscribe this endpoint to its own topic and
    // pass signature verification, so the route rejects every request. Say so at startup.
    if topic_arn.is_none() {
        tracing::error!(
            path = %path,
            "inbound_mail.ses: no topic_arn configured — all requests to this SES \
             endpoint will be rejected until one is set via .with_topic_arn(\"arn:aws:sns:…\")"
        );
    }

    // One client per route for SNS cert fetches. If it cannot be built, the route fails
    // closed with 503.
    #[cfg(feature = "inbound-ses")]
    let http_client = match sns_verify::http_client() {
        Ok(client) => Some(client),
        Err(error) => {
            tracing::error!(
                error = %error,
                "inbound_mail.ses: could not build the SNS HTTP client; every request will be rejected"
            );
            None
        }
    };

    let handler = move |_headers: HeaderMap, body: Bytes| {
        let router = Arc::clone(&router);
        #[cfg(feature = "inbound-ses")]
        let http_client = http_client.clone();
        let topic_arn = topic_arn.clone();
        async move {
            let Some(topic_arn) = topic_arn else {
                return StatusCode::SERVICE_UNAVAILABLE;
            };
            #[cfg(feature = "inbound-ses")]
            let Some(http_client) = http_client else {
                return StatusCode::SERVICE_UNAVAILABLE;
            };

            // Without `inbound-ses` the signature verifier is not compiled in, so accepting
            // requests would bypass SNS authentication.
            #[cfg(not(feature = "inbound-ses"))]
            {
                let _ = topic_arn;
                tracing::error!(
                    "inbound_mail.ses: SES endpoint configured but the `inbound-ses` \
                     Cargo feature is not enabled; all requests are rejected. \
                     Add `inbound-ses` to your feature list."
                );
                return StatusCode::SERVICE_UNAVAILABLE;
            }

            // Decode once. The signature check and the parser read the same value.
            let Ok(json) = serde_json::from_slice::<serde_json::Value>(&body) else {
                return StatusCode::BAD_REQUEST;
            };

            // Verify before parsing.
            #[cfg(feature = "inbound-ses")]
            if !skip_verification
                && let Err(status) = sns_verify::verify(&json, &http_client, &topic_arn).await
            {
                return status;
            }

            match parse_ses_value(&json) {
                #[cfg(feature = "inbound-ses")]
                Ok(SnsParseResult::SubscriptionConfirmation { url }) => {
                    sns_verify::handle_subscription(&http_client, &url, &topic_arn).await
                }
                #[cfg(not(feature = "inbound-ses"))]
                Ok(SnsParseResult::SubscriptionConfirmation { .. }) => StatusCode::OK,
                Ok(SnsParseResult::Email(email)) => match router.dispatch(*email).await {
                    Ok(()) => StatusCode::OK,
                    Err(e) => {
                        tracing::error!(error = %e, "inbound_mail.ses: sync dispatch error");
                        StatusCode::INTERNAL_SERVER_ERROR
                    }
                },
                Err(status) => status,
            }
        }
    };

    axum::Router::new()
        .route(path, post(handler))
        .layer(DefaultBodyLimit::max(50 * 1024 * 1024))
}

fn build_generic_route(
    path: &str,
    signing_key: Option<String>,
    key_configured: bool,
    router: Arc<InboundMailRouter>,
) -> axum::Router<crate::state::AppState> {
    use axum::extract::DefaultBodyLimit;
    use axum::routing::post;

    let handler = move |headers: HeaderMap, body: Bytes| {
        let router = Arc::clone(&router);
        let key = signing_key.clone();
        async move {
            // A key that was configured but did not resolve (e.g. a missing env var) must
            // not silently disable verification.
            if key_configured && key.is_none() {
                tracing::error!(
                    "inbound_mail.generic: signing key env var not resolved; rejecting request"
                );
                return StatusCode::INTERNAL_SERVER_ERROR;
            }
            match parse_generic(body, key.as_deref(), &headers) {
                Ok(email) => match router.dispatch(email).await {
                    Ok(()) => StatusCode::OK,
                    Err(e) => {
                        tracing::error!(error = %e, "inbound_mail.generic: sync dispatch error");
                        StatusCode::INTERNAL_SERVER_ERROR
                    }
                },
                Err(status) => status,
            }
        }
    };

    axum::Router::new()
        .route(path, post(handler))
        .layer(DefaultBodyLimit::max(50 * 1024 * 1024))
}

// ── Unit tests ────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    /// These tests check SNS signatures that an independent signer made: the
    /// `openssl` CLI (`openssl dgst -sha256|-sha1 -sign`) with a throwaway
    /// 2048-bit test key. The message is `Message\nhello\nType\nNotification\n`.
    #[cfg(feature = "inbound-ses")]
    mod sns_rsa_signature {
        use base64::Engine as _;

        const MESSAGE: &[u8] = b"Message\nhello\nType\nNotification\n";
        const SPKI_B64: &[&str] = &[
            "MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEAySwOLz16+HeZdoULynlbMPYU1Vdl",
            "Jm15EKrIUNTQ4yrv9pZmr7Do7MdEkO/FRIbeaA/+ON7FF219KZJlE2K+G4F0S8efe9WE29w5",
            "62cg7mhgQ1xQBXH1a8ZMfogj3nBf5lgjjjWebfW+dcX6ZEmFsT3OINzB4Hk5Vg6jPRpjyeAj",
            "+i3djwkUI+GoIHNnzN/umh7jzt87PoSWna3ew3MOVWgGlQAmYezqUIK49vZgfe+KFtw8O+Tc",
            "X+wyleOTv/y0zWd83eml8SpZP2B3IepNR6+AV43x1fjsKSAaDMwTFMYr4deAn6OoHGdsFbCV",
            "GogetPIHxpZK5xaOw8Xq1mKW4QIDAQAB",
        ];
        const SIG_SHA256_B64: &[&str] = &[
            "rT+uyDM0NQcjJ1T0rHQsPLrWL48/FCHAucxeyVfd5EGpb7ANAkT00omemTO/L6FoOtIA7N+d",
            "HkHcDoDdJaWEKVbsPMlkGNAdWoYBAt7F0DzHfih7J+RyJ0dWwusmM8VQeY5rlkzBO+qSu6tC",
            "6S5W1CqDLgo93sscIVa4qpgyizeanjfx6tgikYVEBX93/90u7QuMRnFbL8DF/bOtj6DggSbW",
            "QTZc3kepV/BvirG13IZLZvHsDbIRY5UuqbQqYDBk6PLw6O4SSTSW1jxHE3pvILfNxcjm1ODO",
            "jfZTyvPZrZTC/fguCtDwJA/JgpXVtFyMvwQQ/zi7B2JKgO5fXKdk8Q==",
        ];
        const SIG_SHA1_B64: &[&str] = &[
            "yG9S2BYs+jrdGFF6rSRAqA1gylVToO55QmGToQy76ZupD/E5ifLjH2PKGQHE+HmqU+cKue49",
            "S+KlD+0kJOHU2DxHl+R5drFPoI3go2IVooyYWvGZz48MxKNOi6oiwOAblIJyzLQcR8bXvvJU",
            "h9SYu+k1nQnFEG/+X9YdUrLRi/IP+a0AZzYv2RXe5xPy/vxr+f+FNi1WDN2GeYcdRctz+f6/",
            "TCB+tutY8252hCKBwoMGQ8JqCjEofJG8S1He/zKA3d7YRrsjzM+j0TAIsz2kGyVGr54VmNYC",
            "0k0YwMiZTt5TK93XV6of1Py29n3fS6s+W0EaVhWnYWGElBBMcM9T4Q==",
        ];

        fn decode(parts: &[&str]) -> Vec<u8> {
            base64::engine::general_purpose::STANDARD
                .decode(parts.concat())
                .expect("test fixture is base64")
        }

        fn verify(sig: &[u8], message: &[u8], version: &str) -> bool {
            super::super::sns_verify::verify_rsa_signature(&decode(SPKI_B64), message, sig, version)
                .is_ok()
        }

        #[test]
        fn version_2_accepts_an_openssl_sha256_signature() {
            assert!(verify(&decode(SIG_SHA256_B64), MESSAGE, "2"));
        }

        #[test]
        fn version_1_accepts_an_openssl_sha1_signature() {
            assert!(verify(&decode(SIG_SHA1_B64), MESSAGE, "1"));
        }

        #[test]
        fn a_changed_message_is_rejected() {
            assert!(!verify(&decode(SIG_SHA256_B64), b"Message\nhellO\n", "2"));
            assert!(!verify(&decode(SIG_SHA1_B64), b"Message\nhellO\n", "1"));
        }

        #[test]
        fn a_signature_for_the_other_hash_is_rejected() {
            assert!(!verify(&decode(SIG_SHA1_B64), MESSAGE, "2"));
            assert!(!verify(&decode(SIG_SHA256_B64), MESSAGE, "1"));
        }
    }

    #[test]
    fn mailgun_signature_is_64_hex_chars() {
        let sig = compute_mailgun_signature("1234", "token", "key");
        assert_eq!(sig.len(), 64);
        assert!(sig.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn mailgun_signature_is_deterministic() {
        assert_eq!(
            compute_mailgun_signature("ts", "tok", "key"),
            compute_mailgun_signature("ts", "tok", "key"),
        );
    }

    #[test]
    fn mailgun_signature_changes_with_input() {
        let a = compute_mailgun_signature("ts1", "tok", "key");
        let b = compute_mailgun_signature("ts2", "tok", "key");
        assert_ne!(a, b);
    }

    #[test]
    fn exact_pattern_case_insensitive() {
        let p = RecipientPattern::Exact("Support@Company.COM".to_string());
        assert!(p.matches("support@company.com"));
        assert!(p.matches("SUPPORT@COMPANY.COM"));
        assert!(!p.matches("other@company.com"));
    }

    #[test]
    fn local_prefix_matches_with_and_without_plus() {
        let p = RecipientPattern::LocalPrefix("ticket".to_string());
        assert!(p.matches("ticket@example.com"));
        assert!(p.matches("ticket+123@example.com"));
        assert!(!p.matches("my-ticket@example.com"));
    }

    #[test]
    fn plus_address_extracts_token() {
        let p = RecipientPattern::PlusAddress {
            local: "replies".to_string(),
            domain: Some("app.example".to_string()),
        };
        assert!(p.matches("replies+abc@app.example"));
        assert!(!p.matches("other+abc@app.example"));
        assert!(!p.matches("replies@app.example"));
        assert_eq!(
            p.extract_token("replies+xyz@app.example"),
            Some("xyz".to_string())
        );
    }

    #[test]
    fn plus_address_without_domain_restriction() {
        let p = RecipientPattern::PlusAddress {
            local: "mail".to_string(),
            domain: None,
        };
        assert!(p.matches("mail+token@any.org"));
        assert_eq!(
            p.extract_token("mail+mytoken@anything.com"),
            Some("mytoken".to_string())
        );
    }

    #[test]
    fn any_pattern_matches_everything() {
        let p = RecipientPattern::Any;
        assert!(p.matches("anyone@example.com"));
        assert!(p.matches(""));
        assert!(p.extract_token("irrelevant@example.com").is_none());
    }

    #[test]
    fn rfc5322_parses_basic_email() {
        let raw = "From: alice@example.com\r\n\
                   To: bob@example.com\r\n\
                   Subject: Hello\r\n\
                   \r\n\
                   Body text here.";
        let email = parse_rfc5322(Bytes::from_static(raw.as_bytes()));
        assert_eq!(email.from, "alice@example.com");
        assert_eq!(email.to, vec!["bob@example.com"]);
        assert_eq!(email.subject, "Hello");
        assert_eq!(email.text_body.as_deref(), Some("Body text here."));
    }

    #[test]
    fn rfc5322_parses_multiple_to_addresses() {
        let raw = "From: alice@example.com\r\n\
                   To: bob@example.com, carol@example.com\r\n\
                   Subject: Multi\r\n\
                   \r\n";
        let email = parse_rfc5322(Bytes::from_static(raw.as_bytes()));
        assert_eq!(email.to.len(), 2);
        assert!(email.to.contains(&"bob@example.com".to_string()));
        assert!(email.to.contains(&"carol@example.com".to_string()));
    }

    #[test]
    fn generic_config_no_signing_key() {
        let c = InboundMailEndpointConfig::generic("/inbound");
        assert!(c.signing_key.is_none());
        assert_eq!(c.provider, InboundMailProvider::Generic);
    }

    #[test]
    fn config_resolve_signing_key_prefers_literal() {
        let c = InboundMailEndpointConfig {
            signing_key: Some("literal".to_string()),
            signing_key_env: Some("SOME_VAR".to_string()),
            ..InboundMailEndpointConfig::generic("/p")
        };
        assert_eq!(c.resolve_signing_key().as_deref(), Some("literal"));
    }

    #[test]
    fn config_resolve_signing_key_falls_back_to_env() {
        temp_env::with_var("TEST_AUTUMN_INBOUND_KEY", Some("from-env"), || {
            let c = InboundMailEndpointConfig {
                signing_key: None,
                signing_key_env: Some("TEST_AUTUMN_INBOUND_KEY".to_string()),
                ..InboundMailEndpointConfig::generic("/p")
            };
            assert_eq!(c.resolve_signing_key().as_deref(), Some("from-env"));
        });
    }

    fn now_ts() -> String {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs())
            .to_string()
    }

    #[test]
    fn mailgun_parse_extreme_timestamp_returns_401_not_panic() {
        // `i64::MIN` would overflow a naive `(now - ts).abs()` in debug builds.
        for ts_str in &[
            i64::MIN.to_string(),
            i64::MAX.to_string(),
            "9999999999999999999".to_string(),
        ] {
            let form: HashMap<String, String> = [
                ("from".to_string(), "u@example.com".to_string()),
                ("to".to_string(), "s@example.com".to_string()),
                ("timestamp".to_string(), ts_str.clone()),
                ("token".to_string(), "tok".to_string()),
                ("signature".to_string(), "sig".to_string()),
            ]
            .into_iter()
            .collect();
            let result = parse_mailgun(&form, "key", Vec::new());
            assert!(
                result.is_err(),
                "extreme timestamp {ts_str} must be rejected, not panic"
            );
        }
    }

    #[test]
    fn mailgun_parse_rejects_invalid_signature() {
        let ts = now_ts();
        let form: HashMap<String, String> = [
            ("from".to_string(), "user@example.com".to_string()),
            ("to".to_string(), "support@company.com".to_string()),
            ("subject".to_string(), "Test".to_string()),
            ("timestamp".to_string(), ts),
            ("token".to_string(), "some-token".to_string()),
            ("signature".to_string(), "deadbeef".repeat(8)),
        ]
        .into_iter()
        .collect();

        let result = parse_mailgun(&form, "correct-key", Vec::new());
        assert!(result.is_err());
        assert_eq!(result.unwrap_err(), StatusCode::UNAUTHORIZED);
    }

    #[test]
    fn mailgun_parse_accepts_valid_signature() {
        let ts = now_ts();
        let tok = "mytoken";
        let key = "my-signing-key";
        let sig = compute_mailgun_signature(&ts, tok, key);

        let form: HashMap<String, String> = [
            ("from".to_string(), "user@example.com".to_string()),
            ("to".to_string(), "support@company.com".to_string()),
            ("subject".to_string(), "Hello".to_string()),
            ("body-plain".to_string(), "Test body".to_string()),
            ("timestamp".to_string(), ts),
            ("token".to_string(), tok.to_string()),
            ("signature".to_string(), sig),
        ]
        .into_iter()
        .collect();

        let result = parse_mailgun(&form, key, Vec::new());
        assert!(result.is_ok());
        let email = result.unwrap();
        assert_eq!(email.from, "user@example.com");
        assert_eq!(email.to, vec!["support@company.com"]);
        assert_eq!(email.subject, "Hello");
        assert_eq!(email.text_body.as_deref(), Some("Test body"));
    }

    #[test]
    fn mailgun_parse_detects_bounce_header() {
        let ts = now_ts();
        let tok = "bouncetoken";
        let key = "bounce-key";
        let sig = compute_mailgun_signature(&ts, tok, key);

        let form: HashMap<String, String> = [
            ("from".to_string(), "MAILER-DAEMON@mailgun.net".to_string()),
            ("to".to_string(), "bounced@company.com".to_string()),
            ("subject".to_string(), "Delivery failed".to_string()),
            ("timestamp".to_string(), ts),
            ("token".to_string(), tok.to_string()),
            ("signature".to_string(), sig),
            (
                "X-Mailgun-Bounced-Address".to_string(),
                "user@bad-domain.com".to_string(),
            ),
        ]
        .into_iter()
        .collect();

        let email = parse_mailgun(&form, key, Vec::new()).unwrap();
        assert!(email.is_bounce, "top-level bounce field must set is_bounce");
        assert!(
            !email.headers.contains_key("x-mailgun-bounced-address"),
            "bounce header must not bleed into forwarded headers map"
        );
    }

    #[test]
    fn mailgun_bounce_not_triggered_by_injected_message_header() {
        let ts = now_ts();
        let tok = "regtoken";
        let key = "spoof-key";
        let sig = compute_mailgun_signature(&ts, tok, key);
        // Simulate Mailgun including the injected header in message-headers JSON.
        let injected_headers = r#"[["X-Mailgun-Bounced-Address", "victim@example.com"]]"#;
        let form: HashMap<String, String> = [
            ("from".to_string(), "attacker@evil.example".to_string()),
            ("to".to_string(), "support@company.com".to_string()),
            ("subject".to_string(), "Normal email".to_string()),
            ("timestamp".to_string(), ts),
            ("token".to_string(), tok.to_string()),
            ("signature".to_string(), sig),
            ("message-headers".to_string(), injected_headers.to_string()),
        ]
        .into_iter()
        .collect();

        let email = parse_mailgun(&form, key, Vec::new()).unwrap();
        assert!(
            !email.is_bounce,
            "injected message-header must not set is_bounce"
        );
    }

    #[test]
    fn token_cache_claims_a_token_once() {
        let cache = MailgunTokenCache::new(8);
        assert_eq!(cache.claim("t1", 1_000, 1_000), TokenClaim::Claimed);
        assert_eq!(cache.claim("t1", 1_000, 1_050), TokenClaim::InFlight);
        cache.complete("t1");
        assert_eq!(cache.claim("t1", 1_000, 1_100), TokenClaim::Seen);
        assert_eq!(cache.claim("t2", 1_000, 1_100), TokenClaim::Claimed);
    }

    #[test]
    fn token_cache_release_allows_a_new_claim() {
        let cache = MailgunTokenCache::new(8);
        assert_eq!(cache.claim("t1", 1_000, 1_000), TokenClaim::Claimed);
        cache.release("t1");
        assert_eq!(cache.claim("t1", 1_000, 1_010), TokenClaim::Claimed);
    }

    #[test]
    fn held_token_drop_releases_and_keep_retains() {
        let cache = Arc::new(MailgunTokenCache::new(8));
        assert_eq!(cache.claim("t1", 1_000, 1_000), TokenClaim::Claimed);
        drop(HeldToken::new(Arc::clone(&cache), "t1"));
        assert_eq!(cache.claim("t1", 1_000, 1_000), TokenClaim::Claimed);
        HeldToken::new(Arc::clone(&cache), "t1").keep();
        assert_eq!(cache.claim("t1", 1_000, 1_000), TokenClaim::Seen);
    }

    #[tokio::test]
    async fn held_token_is_released_when_its_future_is_cancelled() {
        let cache = Arc::new(MailgunTokenCache::new(8));
        assert_eq!(cache.claim("t1", 1_000, 1_000), TokenClaim::Claimed);
        let held = HeldToken::new(Arc::clone(&cache), "t1");
        let dispatch = async move {
            std::future::pending::<()>().await;
            held.keep();
        };
        let timed_out = tokio::time::timeout(std::time::Duration::from_millis(10), dispatch).await;
        assert!(timed_out.is_err());
        assert_eq!(cache.claim("t1", 1_000, 1_000), TokenClaim::Claimed);
    }

    #[test]
    fn token_cache_full_of_live_tokens_refuses() {
        let cache = MailgunTokenCache::new(2);
        assert_eq!(cache.claim("a", 1_000, 1_000), TokenClaim::Claimed);
        assert_eq!(cache.claim("b", 1_000, 1_000), TokenClaim::Claimed);
        assert_eq!(cache.claim("c", 1_000, 1_000), TokenClaim::Full);
        // A token already held is still reported when the cache is full.
        cache.complete("a");
        assert_eq!(cache.claim("a", 1_000, 1_000), TokenClaim::Seen);
        assert_eq!(cache.claim("b", 1_000, 1_000), TokenClaim::InFlight);
    }

    #[test]
    fn token_cache_drops_tokens_outside_the_window_when_full() {
        let cache = MailgunTokenCache::new(2);
        assert_eq!(cache.claim("old", 1_000, 1_000), TokenClaim::Claimed);
        assert_eq!(cache.claim("live", 1_250, 1_250), TokenClaim::Claimed);
        // At 1_301 "old" is 301 s from now, out of the window; "live" is 51 s.
        assert_eq!(cache.claim("new", 1_301, 1_301), TokenClaim::Claimed);
        assert_eq!(cache.claim("live", 1_250, 1_301), TokenClaim::InFlight);
        // The cache forgot "old". The timestamp check rejects it at this time.
        assert_eq!(cache.claim("old", 1_000, 1_301), TokenClaim::Full);
    }

    #[test]
    fn mailgun_empty_key_returns_500() {
        let result = parse_mailgun(&HashMap::new(), "", Vec::new());
        assert_eq!(result.unwrap_err(), StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[test]
    fn mailgun_merges_recipient_into_to() {
        let ts = now_ts();
        let tok = "tok";
        let key = "k";
        let sig = compute_mailgun_signature(&ts, tok, key);
        let form: HashMap<String, String> = [
            ("from".to_string(), "u@example.com".to_string()),
            ("to".to_string(), "a@example.com".to_string()),
            ("recipient".to_string(), "b@example.com".to_string()),
            ("timestamp".to_string(), ts),
            ("token".to_string(), tok.to_string()),
            ("signature".to_string(), sig),
        ]
        .into_iter()
        .collect();
        let email = parse_mailgun(&form, key, Vec::new()).unwrap();
        assert!(email.to.contains(&"a@example.com".to_string()));
        assert!(email.to.contains(&"b@example.com".to_string()));
    }

    #[test]
    fn mailgun_display_name_stripped_from_to() {
        let ts = now_ts();
        let tok = "tok2";
        let key = "k2";
        let sig = compute_mailgun_signature(&ts, tok, key);
        let form: HashMap<String, String> = [
            ("from".to_string(), "u@example.com".to_string()),
            (
                "to".to_string(),
                "Support <support@company.com>".to_string(),
            ),
            ("timestamp".to_string(), ts),
            ("token".to_string(), tok.to_string()),
            ("signature".to_string(), sig),
        ]
        .into_iter()
        .collect();
        let email = parse_mailgun(&form, key, Vec::new()).unwrap();
        assert!(email.to.contains(&"support@company.com".to_string()));
    }

    #[test]
    fn mailgun_spam_report_populated() {
        let ts = now_ts();
        let tok = "spam-tok";
        let key = "spam-key";
        let sig = compute_mailgun_signature(&ts, tok, key);
        let form: HashMap<String, String> = [
            ("from".to_string(), "u@example.com".to_string()),
            ("to".to_string(), "r@example.com".to_string()),
            ("timestamp".to_string(), ts),
            ("token".to_string(), tok.to_string()),
            ("signature".to_string(), sig),
            ("X-Mailgun-Spam-Score".to_string(), "5.7".to_string()),
            ("X-Mailgun-Sflag".to_string(), "Yes".to_string()),
        ]
        .into_iter()
        .collect();
        let email = parse_mailgun(&form, key, Vec::new()).unwrap();
        let report = email.spam_report.unwrap();
        assert!((report.score.unwrap() - 5.7_f64).abs() < 0.01);
        assert_eq!(report.verdict.as_deref(), Some("Yes"));
    }

    #[test]
    fn generic_empty_key_returns_500() {
        let headers = HeaderMap::new();
        let result = parse_generic(Bytes::from("test"), Some(""), &headers);
        assert_eq!(result.unwrap_err(), StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[test]
    fn generic_invalid_signature_returns_401() {
        let mut headers = HeaderMap::new();
        headers.insert(
            http::header::HeaderName::from_static("x-inbound-signature"),
            "badhex".parse().unwrap(),
        );
        let result = parse_generic(Bytes::from("body"), Some("key"), &headers);
        assert_eq!(result.unwrap_err(), StatusCode::UNAUTHORIZED);
    }

    #[test]
    fn generic_no_key_passes_through() {
        let headers = HeaderMap::new();
        let raw = "From: a@b.com\r\nTo: c@d.com\r\nSubject: S\r\n\r\nB";
        let result = parse_generic(Bytes::from(raw), None, &headers);
        assert!(result.is_ok());
        assert_eq!(result.unwrap().subject, "S");
    }

    #[test]
    fn parse_ses_subscription_confirmation() {
        let payload = serde_json::json!({
            "Type": "SubscriptionConfirmation",
            "SubscribeURL": "https://sns.example.com/confirm?token=abc"
        });
        let body = Bytes::from(payload.to_string());
        let result = parse_ses(&body);
        assert!(
            matches!(result, Ok(SnsParseResult::SubscriptionConfirmation { .. })),
            "expected SubscriptionConfirmation"
        );
    }

    #[test]
    fn parse_ses_notification_base64_email() {
        use base64::Engine as _;
        let raw =
            "From: sender@example.com\r\nTo: recv@example.com\r\nSubject: SES-Base64\r\n\r\nHi";
        let encoded = base64::engine::general_purpose::STANDARD.encode(raw);
        let sns = serde_json::json!({ "Type": "Notification", "Message": encoded });
        let result = parse_ses(&Bytes::from(sns.to_string()));
        let Ok(SnsParseResult::Email(email)) = result else {
            panic!("expected Email result, got: {result:?}");
        };
        assert_eq!(email.subject, "SES-Base64");
    }

    #[test]
    fn parse_ses_notification_nested_content_field() {
        use base64::Engine as _;
        let raw = "From: sender@example.com\r\nTo: dest@example.com\r\nSubject: Nested\r\n\r\nBody";
        let encoded = base64::engine::general_purpose::STANDARD.encode(raw);
        let msg_json = serde_json::json!({ "content": encoded });
        let sns = serde_json::json!({
            "Type": "Notification",
            "Message": msg_json.to_string()
        });
        let result = parse_ses(&Bytes::from(sns.to_string()));
        let Ok(SnsParseResult::Email(email)) = result else {
            panic!("expected Email, got: {result:?}");
        };
        assert_eq!(email.subject, "Nested");
    }

    #[test]
    fn parse_ses_unknown_type_returns_400() {
        let result = parse_ses(&Bytes::from("{}"));
        assert_eq!(result.unwrap_err(), StatusCode::BAD_REQUEST);
    }

    #[test]
    fn decode_rfc2047_plain_subject_unchanged() {
        assert_eq!(decode_rfc2047("Hello world"), "Hello world");
    }

    #[test]
    fn decode_rfc2047_base64_utf8() {
        use base64::Engine as _;
        let text = "Héllo";
        let b64 = base64::engine::general_purpose::STANDARD.encode(text.as_bytes());
        let encoded = format!("=?UTF-8?B?{b64}?=");
        assert_eq!(decode_rfc2047(&encoded), text);
    }

    #[test]
    fn decode_rfc2047_q_encoding() {
        let encoded = "=?UTF-8?Q?Hello_World?=";
        assert_eq!(decode_rfc2047(encoded), "Hello World");
    }

    #[test]
    fn decode_rfc2047_q_hex_sequence() {
        let encoded = "=?UTF-8?Q?caf=C3=A9?=";
        assert_eq!(decode_rfc2047(encoded), "café");
    }

    #[test]
    fn decode_rfc2047_adjacent_words_no_space() {
        // The space between the words is dropped; the one in " World" is encoded text.
        use base64::Engine as _;
        let w1 = base64::engine::general_purpose::STANDARD.encode("Hello");
        let w2 = base64::engine::general_purpose::STANDARD.encode(" World");
        let encoded = format!("=?UTF-8?B?{w1}?= =?UTF-8?B?{w2}?=");
        assert_eq!(decode_rfc2047(&encoded), "Hello World");
    }

    #[test]
    fn decode_rfc2047_mixed_literal_and_encoded() {
        use base64::Engine as _;
        let b64 = base64::engine::general_purpose::STANDARD.encode("World");
        let encoded = format!("Hello =?UTF-8?B?{b64}?=");
        assert_eq!(decode_rfc2047(&encoded), "Hello World");
    }

    #[test]
    fn decode_transfer_encoding_passthrough_for_7bit() {
        assert_eq!(
            decode_transfer_encoding("Hello world", "7bit"),
            "Hello world"
        );
    }

    #[test]
    fn decode_transfer_encoding_base64_decodes() {
        use base64::Engine as _;
        let plain = "Hello, MIME world!";
        let encoded = base64::engine::general_purpose::STANDARD.encode(plain);
        assert_eq!(decode_transfer_encoding(&encoded, "base64"), plain);
    }

    #[test]
    fn decode_transfer_encoding_base64_with_whitespace() {
        // Base64 encoded across lines (as email clients produce).
        use base64::Engine as _;
        let plain = "Hello";
        let encoded = base64::engine::general_purpose::STANDARD.encode(plain);
        let with_ws = format!("{encoded}\r\n");
        assert_eq!(decode_transfer_encoding(&with_ws, "base64"), plain);
    }

    #[test]
    fn decode_transfer_encoding_quoted_printable() {
        let qp = "Subject=3A Hello=20World";
        assert_eq!(
            decode_transfer_encoding(qp, "quoted-printable"),
            "Subject: Hello World"
        );
    }

    #[test]
    fn decode_quoted_printable_soft_line_break() {
        let qp = "long line=\r\ncontinued";
        assert_eq!(decode_quoted_printable(qp), "long linecontinued");
    }

    #[test]
    fn decode_quoted_printable_literal_equals() {
        let qp = "price=3D10";
        assert_eq!(decode_quoted_printable(qp), "price=10");
    }

    #[test]
    fn extract_multipart_bodies_base64_decoded() {
        use base64::Engine as _;
        let b = "boundary99";
        let plain = "Decoded body text";
        let encoded = base64::engine::general_purpose::STANDARD.encode(plain);
        let body = format!(
            "--{b}\r\nContent-Type: text/plain\r\nContent-Transfer-Encoding: base64\r\n\r\n{encoded}\r\n--{b}--\r\n"
        );
        let ct = format!("multipart/mixed; boundary={b}");
        let (text, _html, _) = extract_multipart_bodies(body.as_bytes(), &ct);
        assert_eq!(text.unwrap(), plain);
    }

    #[test]
    fn extract_multipart_bodies_quoted_printable_decoded() {
        let b = "bnd";
        let body = format!(
            "--{b}\r\nContent-Type: text/plain\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\nHello=20World\r\n--{b}--\r\n"
        );
        let ct = format!("multipart/mixed; boundary={b}");
        let (text, _html, _) = extract_multipart_bodies(body.as_bytes(), &ct);
        assert_eq!(text.unwrap(), "Hello World");
    }

    #[test]
    fn extract_boundary_parses_unquoted() {
        assert_eq!(
            extract_boundary("multipart/mixed; boundary=abc123"),
            Some("abc123".to_string())
        );
    }

    #[test]
    fn extract_boundary_parses_quoted() {
        assert_eq!(
            extract_boundary("multipart/mixed; boundary=\"abc=123\""),
            Some("abc=123".to_string())
        );
    }

    #[test]
    fn extract_boundary_returns_none_for_plain_content_type() {
        assert!(extract_boundary("text/plain").is_none());
    }

    #[test]
    fn extract_multipart_bodies_text_and_html() {
        let b = "boundary42";
        let body = format!(
            "--{b}\r\nContent-Type: text/plain\r\n\r\nHello text\r\n\
             --{b}\r\nContent-Type: text/html\r\n\r\n<b>Hello</b>\r\n\
             --{b}--\r\n"
        );
        let ct = format!("multipart/alternative; boundary={b}");
        let (text, html, _) = extract_multipart_bodies(body.as_bytes(), &ct);
        assert_eq!(text.as_deref(), Some("Hello text"));
        assert_eq!(html.as_deref(), Some("<b>Hello</b>"));
    }

    #[test]
    fn extract_multipart_bodies_no_boundary_returns_body_as_text() {
        let (text, html, _) = extract_multipart_bodies(b"plain text", "text/plain");
        assert_eq!(text.as_deref(), Some("plain text"));
        assert!(html.is_none());
    }

    #[test]
    fn rfc5322_parses_multipart_body() {
        let b = "TESTBOUNDARY";
        let raw = format!(
            "From: a@b.com\r\nTo: c@d.com\r\nSubject: Multi\r\n\
             Content-Type: multipart/alternative; boundary={b}\r\n\r\n\
             --{b}\r\nContent-Type: text/plain\r\n\r\nText part\r\n\
             --{b}\r\nContent-Type: text/html\r\n\r\n<p>HTML</p>\r\n\
             --{b}--\r\n"
        );
        let email = parse_rfc5322(Bytes::from(raw));
        assert_eq!(email.text_body.as_deref(), Some("Text part"));
        assert_eq!(email.html_body.as_deref(), Some("<p>HTML</p>"));
    }

    #[test]
    fn rfc5322_html_only_body() {
        let raw = "From: a@b.com\r\nTo: c@d.com\r\nContent-Type: text/html\r\n\r\n<p>Hello</p>";
        let email = parse_rfc5322(Bytes::from_static(raw.as_bytes()));
        assert!(email.text_body.is_none());
        assert_eq!(email.html_body.as_deref(), Some("<p>Hello</p>"));
    }

    #[test]
    fn primary_recipient_returns_first_to() {
        let email = InboundEmail {
            from: "a@b.com".to_string(),
            to: vec!["first@x.com".to_string(), "second@x.com".to_string()],
            cc: vec![],
            subject: String::new(),
            text_body: None,
            html_body: None,
            headers: HashMap::new(),
            attachments: vec![],
            spam_report: None,
            raw: Bytes::new(),
            plus_token: None,
            is_bounce: false,
            bounced_address: None,
            complained_address: None,
        };
        assert_eq!(email.primary_recipient(), Some("first@x.com"));
    }

    #[test]
    fn find_subslice_basic_cases() {
        assert_eq!(find_subslice(b"hello world", b"world"), Some(6));
        assert_eq!(find_subslice(b"hello world", b"xyz"), None);
        assert_eq!(find_subslice(b"", b"abc"), None);
        assert_eq!(find_subslice(b"abc", b"abc"), Some(0));
        assert_eq!(find_subslice(b"aabb", b""), Some(0));
    }

    #[test]
    fn parse_mailgun_form_data_binary_file_preserved() {
        let b = "formbnd";
        let binary_payload: &[u8] = &[0x80u8, 0xFFu8, 0x00u8, 0x42u8];
        let mut body: Vec<u8> = Vec::new();
        body.extend_from_slice(
            format!("--{b}\r\nContent-Disposition: form-data; name=\"field1\"\r\n\r\nvalue1\r\n")
                .as_bytes(),
        );
        body.extend_from_slice(
            format!(
                "--{b}\r\nContent-Disposition: form-data; name=\"attachment-1\"; \
                 filename=\"test.bin\"\r\nContent-Type: application/octet-stream\r\n\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(binary_payload);
        body.extend_from_slice(format!("\r\n--{b}--\r\n").as_bytes());

        let ct = format!("multipart/form-data; boundary={b}");
        let (fields, files) = parse_mailgun_form_data(&body, &ct);

        assert_eq!(fields.get("field1").map(String::as_str), Some("value1"));
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].filename.as_deref(), Some("test.bin"));
        assert_eq!(files[0].data.as_ref(), binary_payload);
    }

    #[test]
    fn extract_multipart_bodies_collects_attachment() {
        let b = "bndatt";
        let body = format!(
            "--{b}\r\nContent-Type: text/plain\r\n\r\nText body\r\n\
             --{b}\r\nContent-Type: application/pdf\r\n\
             Content-Disposition: attachment; filename=\"doc.pdf\"\r\n\r\nPDFdata\r\n\
             --{b}--\r\n"
        );
        let ct = format!("multipart/mixed; boundary={b}");
        let (text, html, atts) = extract_multipart_bodies(body.as_bytes(), &ct);
        assert_eq!(text.as_deref(), Some("Text body"));
        assert!(html.is_none());
        assert_eq!(atts.len(), 1);
        assert_eq!(atts[0].filename.as_deref(), Some("doc.pdf"));
        assert_eq!(atts[0].content_type, "application/pdf");
        assert_eq!(atts[0].data.as_ref(), b"PDFdata");
    }

    #[test]
    fn extract_multipart_bodies_nested_multipart_alternative() {
        let inner = "inner42";
        let outer = "outer42";
        let inner_body = format!(
            "--{inner}\r\nContent-Type: text/plain\r\n\r\nPlain text\r\n\
             --{inner}\r\nContent-Type: text/html\r\n\r\n<b>HTML</b>\r\n\
             --{inner}--\r\n"
        );
        let body = format!(
            "--{outer}\r\nContent-Type: multipart/alternative; boundary={inner}\r\n\r\n\
             {inner_body}\
             --{outer}--\r\n"
        );
        let ct = format!("multipart/mixed; boundary={outer}");
        let (text, html, _) = extract_multipart_bodies(body.as_bytes(), &ct);
        assert_eq!(text.as_deref(), Some("Plain text"));
        assert_eq!(html.as_deref(), Some("<b>HTML</b>"));
    }

    #[test]
    fn parse_ses_notification_json_message_no_content_returns_422() {
        // Message is valid JSON but missing the required "content" field.
        let msg_json = serde_json::json!({ "other_field": "value" });
        let sns = serde_json::json!({
            "Type": "Notification",
            "Message": msg_json.to_string()
        });
        let result = parse_ses(&Bytes::from(sns.to_string()));
        assert_eq!(result.unwrap_err(), StatusCode::UNPROCESSABLE_ENTITY);
    }

    /// The SNS origin policy for `SigningCertURL` and `SubscribeURL`.
    #[cfg(feature = "inbound-ses")]
    mod sns_url_policy {
        use super::super::sns_verify;

        fn cert_ok(raw: &str) -> bool {
            sns_verify::SnsCertUrl::parse(raw).is_some()
        }

        #[test]
        fn accepts_documented_sns_cert_urls() {
            for raw in [
                "https://sns.us-east-1.amazonaws.com/SimpleNotificationService-9c6465fa7f48f5cacd23014631ec1136.pem",
                "https://sns.ap-southeast-2.amazonaws.com/cert.pem",
                "https://sns.us-gov-west-1.amazonaws.com/SimpleNotificationService-abc.pem",
                "https://sns.cn-north-1.amazonaws.com.cn/cert.pem",
                "https://sns.cn-northwest-1.amazonaws.com.cn/cert.pem",
            ] {
                assert!(cert_ok(raw), "must accept {raw}");
            }
        }

        #[test]
        fn rejects_userinfo_in_cert_url() {
            for raw in [
                "https://sns.us-east-1.amazonaws.com@attacker.s3.amazonaws.com/cert.pem",
                "https://sns.us-east-1.amazonaws.com:x@attacker.s3.amazonaws.com/cert.pem",
                "https://user@sns.us-east-1.amazonaws.com/cert.pem",
                "https://:pw@sns.us-east-1.amazonaws.com/cert.pem",
            ] {
                assert!(!cert_ok(raw), "must reject {raw}");
            }
        }

        #[test]
        fn rejects_encoded_or_alternate_delimiters_in_cert_url() {
            for raw in [
                "https://sns.us-east-1.amazonaws.com%40attacker.s3.amazonaws.com/cert.pem",
                "https://sns.us-east-1.amazonaws.com\\@attacker.s3.amazonaws.com/cert.pem",
                "https://sns.us-east-1.amazonaws.com\\.attacker.s3.amazonaws.com/cert.pem",
                "https://sns.us-east-1.amazon\taws.com/cert.pem",
                "https://sns.us-east-1.amazonaws.com/%2e%2e/cert.pem",
                "https://sns.us-east-1.amazonaws.com/a%2Fb.pem",
                "https://sns.us-east-1.amazonaws.com/x/../cert.pem",
                "https://SNS.us-east-1.amazonaws.com/cert.pem",
                " https://sns.us-east-1.amazonaws.com/cert.pem",
            ] {
                assert!(!cert_ok(raw), "must reject {raw:?}");
            }
        }

        #[test]
        fn rejects_explicit_port_in_cert_url() {
            for raw in [
                "https://sns.us-east-1.amazonaws.com:443/cert.pem",
                "https://sns.us-east-1.amazonaws.com:8443/cert.pem",
            ] {
                assert!(!cert_ok(raw), "must reject {raw}");
            }
        }

        #[test]
        fn rejects_non_sns_hosts_in_cert_url() {
            for raw in [
                "http://sns.us-east-1.amazonaws.com/cert.pem",
                "https://evil.com/cert.pem",
                "https://s3.amazonaws.com/cert.pem",
                "https://sns..amazonaws.com/cert.pem",
                "https://sns.amazonaws.com/cert.pem",
                // An S3 bucket named `sns.us-east-1`.
                "https://sns.us-east-1.s3.amazonaws.com/cert.pem",
                "https://sns.attacker.us-east-1.amazonaws.com/cert.pem",
                "https://sns.us-east-1.amazonaws.com.attacker.com/cert.pem",
                "https://sns.us-east-1.amazonaws.com./cert.pem",
                "https://xsns.us-east-1.amazonaws.com/cert.pem",
                "https://sns.-.amazonaws.com/cert.pem",
                "https://sns.us_east_1.amazonaws.com/cert.pem",
                // The region and the partition domain must agree.
                "https://sns.us-east-1.amazonaws.com.cn/cert.pem",
                "https://sns.cn-north-1.amazonaws.com/cert.pem",
                "https://127.0.0.1/cert.pem",
                "https://[::1]/cert.pem",
            ] {
                assert!(!cert_ok(raw), "must reject {raw}");
            }
        }

        const TOPIC: &str = "arn:aws:sns:us-west-2:123456789012:MyTopic";

        fn subscribe_ok(raw: &str) -> bool {
            sns_verify::SnsSubscribeUrl::parse(raw, TOPIC).is_some()
        }

        #[test]
        fn accepts_documented_subscribe_urls() {
            for raw in [
                "https://sns.us-west-2.amazonaws.com/?Action=ConfirmSubscription&TopicArn=arn:aws:sns:us-west-2:123456789012:MyTopic&Token=2336412f37",
                "https://sns.us-west-2.amazonaws.com/?Action=ConfirmSubscription&TopicArn=arn%3Aaws%3Asns%3Aus-west-2%3A123456789012%3AMyTopic&Token=t",
                "https://sns.cn-north-1.amazonaws.com.cn/?Action=ConfirmSubscription&TopicArn=arn:aws:sns:us-west-2:123456789012:MyTopic&Token=t",
            ] {
                assert!(subscribe_ok(raw), "must accept {raw}");
            }
        }

        #[test]
        fn rejects_subscribe_urls_outside_sns() {
            let q = format!("?Action=ConfirmSubscription&TopicArn={TOPIC}&Token=t");
            for raw in [
                format!("https://sns.example.com/{q}"),
                format!("https://sns.us-west-2.amazonaws.com@attacker.example/{q}"),
                format!("https://x@sns.us-west-2.amazonaws.com/{q}"),
                format!("https://sns.us-west-2.amazonaws.com:443/{q}"),
                format!("https://sns.us-west-2.amazonaws.com\\@attacker.example/{q}"),
                format!("https://sns.us-west-2.amazonaws.com%40attacker.example/{q}"),
                format!("http://sns.us-west-2.amazonaws.com/{q}"),
                format!("https://169.254.169.254/{q}"),
                format!("https://sns.us-west-2.s3.amazonaws.com/{q}"),
                format!("https://sns.us-west-2.amazonaws.com/other{q}"),
                format!("https://sns.us-west-2.amazonaws.com/{q}#x"),
            ] {
                assert!(!subscribe_ok(&raw), "must reject {raw}");
            }
        }

        #[test]
        fn rejects_subscribe_urls_with_a_wrong_action_or_topic() {
            for raw in [
                "https://sns.us-west-2.amazonaws.com/?Action=Publish&TopicArn=arn:aws:sns:us-west-2:123456789012:MyTopic",
                "https://sns.us-west-2.amazonaws.com/?TopicArn=arn:aws:sns:us-west-2:123456789012:MyTopic&Token=t",
                "https://sns.us-west-2.amazonaws.com/?Action=ConfirmSubscription&Token=t",
                "https://sns.us-west-2.amazonaws.com/?Action=ConfirmSubscription&TopicArn=arn:aws:sns:us-west-2:999999999999:MyTopic",
                "https://sns.us-west-2.amazonaws.com/?Action=ConfirmSubscription&Action=Publish&TopicArn=arn:aws:sns:us-west-2:123456789012:MyTopic",
                "https://sns.us-west-2.amazonaws.com/?Action=ConfirmSubscription&TopicArn=arn:aws:sns:us-west-2:123456789012:MyTopic&TopicArn=x",
                "https://sns.us-west-2.amazonaws.com/?Action=ConfirmSubscription&TopicArn=arn:aws:sns:us-west-2:123456789012:MyTopic&action=DeleteTopic",
            ] {
                assert!(!subscribe_ok(raw), "must reject {raw}");
            }
        }

        proptest::proptest! {
            /// User info before an SNS host never passes, for all values.
            #[test]
            fn userinfo_before_an_sns_host_never_passes(user in "[!-~]{0,40}") {
                let raw = format!("https://{user}@sns.us-east-1.amazonaws.com/cert.pem");
                proptest::prop_assert!(!cert_ok(&raw));
                let raw = format!(
                    "https://{user}@sns.us-west-2.amazonaws.com/?Action=ConfirmSubscription&TopicArn={TOPIC}"
                );
                proptest::prop_assert!(!subscribe_ok(&raw));
            }

            /// An accepted URL starts with `https://<sns host>/`.
            #[test]
            fn an_accepted_cert_url_connects_to_the_host_it_names(
                prefix in proptest::prop_oneof![
                    3 => proptest::strategy::Just("sns.".to_string()),
                    1 => "[a-z0-9.@:%\\\\-]{0,30}",
                ],
                region in "[a-z]{2}(-[a-z]{2,8}){1,2}-[0-9]",
                suffix in proptest::prop_oneof![
                    2 => proptest::strategy::Just(".amazonaws.com".to_string()),
                    2 => proptest::strategy::Just(".amazonaws.com.cn".to_string()),
                    1 => "[a-z0-9.@:%-]{0,20}",
                ],
                name in "[A-Za-z0-9_-]{1,12}",
            ) {
                let raw = format!("https://{prefix}{region}{suffix}/{name}.pem");
                if cert_ok(&raw) {
                    let url = url::Url::parse(&raw).unwrap();
                    let host = url.host_str().unwrap();
                    proptest::prop_assert!(host.starts_with("sns."));
                    proptest::prop_assert!(
                        host.ends_with(".amazonaws.com") || host.ends_with(".amazonaws.com.cn")
                    );
                    proptest::prop_assert!(url.username().is_empty() && url.password().is_none());
                    proptest::prop_assert_eq!(url.port(), None);
                    let origin = format!("https://{host}/");
                    proptest::prop_assert!(raw.starts_with(&origin));
                }
            }
        }

        #[test]
        fn rejects_cert_urls_that_are_not_one_pem_file() {
            for raw in [
                "https://sns.us-east-1.amazonaws.com/",
                "https://sns.us-east-1.amazonaws.com/cert.txt",
                "https://sns.us-east-1.amazonaws.com/a/cert.pem",
                "https://sns.us-east-1.amazonaws.com/cert.pem?x=1",
                "https://sns.us-east-1.amazonaws.com/cert.pem#x",
                "https://sns.us-east-1.amazonaws.com/.pem",
            ] {
                assert!(!cert_ok(raw), "must reject {raw}");
            }
        }
    }

    /// `verify` must refuse a bad key source before it opens a connection.
    #[cfg(feature = "inbound-ses")]
    mod sns_verify_key_source {
        use std::net::SocketAddr;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        use http::StatusCode;

        const TOPIC: &str = "arn:aws:sns:us-east-1:123456789012:inbound";

        /// A TCP listener that counts connections and closes each one immediately.
        async fn counting_listener() -> (SocketAddr, Arc<AtomicUsize>) {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let hits = Arc::new(AtomicUsize::new(0));
            let counter = Arc::clone(&hits);
            tokio::spawn(async move {
                while let Ok((stream, _)) = listener.accept().await {
                    counter.fetch_add(1, Ordering::SeqCst);
                    drop(stream);
                }
            });
            (addr, hits)
        }

        /// A client that sends every named host to `addr`, with no proxy.
        fn client_to(addr: SocketAddr, hosts: &[&str]) -> reqwest::Client {
            hosts
                .iter()
                .fold(
                    crate::reqwest_tls::client_builder().no_proxy(),
                    |b, host| b.resolve(host, addr),
                )
                .build()
                .unwrap()
        }

        fn notification(cert_url: &str, topic: &str) -> serde_json::Value {
            serde_json::json!({
                "Type": "Notification",
                "MessageId": "m-1",
                "Message": "forged",
                "Timestamp": "2026-11-14T00:00:00.000Z",
                "TopicArn": topic,
                "SignatureVersion": "2",
                "Signature": "AAAA",
                "SigningCertURL": cert_url,
            })
        }

        /// `verify` skips every check when this variable is `1`.
        fn assert_verification_on() {
            assert_ne!(
                std::env::var("AUTUMN_SES_SKIP_SNS_VERIFICATION").as_deref(),
                Ok("1"),
                "unset AUTUMN_SES_SKIP_SNS_VERIFICATION to run this test"
            );
        }

        /// Positive control: the harness sees a fetch when the checks pass.
        #[tokio::test]
        async fn valid_cert_url_and_topic_reach_the_fetch() {
            assert_verification_on();
            let (addr, hits) = counting_listener().await;
            let client = client_to(addr, &["sns.us-east-1.amazonaws.com"]);
            let json = notification("https://sns.us-east-1.amazonaws.com/cert.pem", TOPIC);
            let status = super::super::sns_verify::verify(&json, &client, TOPIC).await;
            assert_eq!(status, Err(StatusCode::BAD_GATEWAY));
            assert_eq!(hits.load(Ordering::SeqCst), 1, "one certificate fetch");
        }

        #[tokio::test]
        async fn a_valid_subscribe_url_reaches_the_fetch() {
            let (addr, hits) = counting_listener().await;
            let client = client_to(addr, &["sns.us-east-1.amazonaws.com"]);
            let raw = format!(
                "https://sns.us-east-1.amazonaws.com/?Action=ConfirmSubscription&TopicArn={TOPIC}&Token=t"
            );
            let status = super::super::sns_verify::handle_subscription(&client, &raw, TOPIC).await;
            assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
            assert_eq!(hits.load(Ordering::SeqCst), 1, "one confirmation fetch");
        }

        #[tokio::test]
        async fn a_userinfo_subscribe_url_is_rejected_without_a_fetch() {
            let (addr, hits) = counting_listener().await;
            let client = client_to(
                addr,
                &["attacker.s3.amazonaws.com", "sns.us-east-1.amazonaws.com"],
            );
            let raw = format!(
                "https://sns.us-east-1.amazonaws.com@attacker.s3.amazonaws.com/\
                 ?Action=ConfirmSubscription&TopicArn={TOPIC}&Token=t"
            );
            let status = super::super::sns_verify::handle_subscription(&client, &raw, TOPIC).await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
            assert_eq!(hits.load(Ordering::SeqCst), 0, "no confirmation fetch");
        }

        #[tokio::test]
        async fn userinfo_cert_url_is_rejected_without_a_fetch() {
            assert_verification_on();
            let (addr, hits) = counting_listener().await;
            let client = client_to(
                addr,
                &["attacker.s3.amazonaws.com", "sns.us-east-1.amazonaws.com"],
            );
            let json = notification(
                "https://sns.us-east-1.amazonaws.com@attacker.s3.amazonaws.com/cert.pem",
                TOPIC,
            );
            let status = super::super::sns_verify::verify(&json, &client, TOPIC).await;
            assert_eq!(status, Err(StatusCode::UNAUTHORIZED));
            assert_eq!(hits.load(Ordering::SeqCst), 0, "no certificate fetch");
        }

        #[tokio::test]
        async fn wrong_topic_is_rejected_without_a_fetch() {
            assert_verification_on();
            let (addr, hits) = counting_listener().await;
            let client = client_to(addr, &["sns.us-east-1.amazonaws.com"]);
            let json = notification(
                "https://sns.us-east-1.amazonaws.com/cert.pem",
                "arn:aws:sns:us-east-1:999999999999:other",
            );
            let status = super::super::sns_verify::verify(&json, &client, TOPIC).await;
            assert_eq!(status, Err(StatusCode::UNAUTHORIZED));
            assert_eq!(hits.load(Ordering::SeqCst), 0, "no certificate fetch");
        }
    }

    /// Fetch limits, against a local plain-HTTP server.
    #[cfg(feature = "inbound-ses")]
    mod sns_fetch {
        use std::net::SocketAddr;
        use std::sync::{Arc, Mutex};

        use http::StatusCode;
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        use super::super::sns_verify::{self, SnsCertUrl, SnsSubscribeUrl};

        const PEM: &str = "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n";

        /// Serve one raw HTTP response per request. Record each request path.
        async fn raw_server(reply: fn(&str) -> String) -> (SocketAddr, Arc<Mutex<Vec<String>>>) {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let paths = Arc::new(Mutex::new(Vec::new()));
            let seen = Arc::clone(&paths);
            tokio::spawn(async move {
                while let Ok((mut stream, _)) = listener.accept().await {
                    let mut head = Vec::new();
                    let mut buf = [0u8; 1024];
                    while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                        match stream.read(&mut buf).await {
                            Ok(0) | Err(_) => break,
                            Ok(n) => head.extend_from_slice(&buf[..n]),
                        }
                    }
                    let head = String::from_utf8_lossy(&head);
                    let path = head.split(' ').nth(1).unwrap_or("").to_string();
                    let response = reply(&path);
                    seen.lock().unwrap().push(path);
                    let _ = stream.write_all(response.as_bytes()).await;
                    let _ = stream.shutdown().await;
                }
            });
            (addr, paths)
        }

        fn ok(body: &str) -> String {
            format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
        }

        fn redirect(_: &str) -> String {
            "HTTP/1.1 302 Found\r\nLocation: /target\r\nContent-Length: 0\r\n\
             Connection: close\r\n\r\n"
                .to_string()
        }

        fn client() -> reqwest::Client {
            sns_verify::http_client_builder()
                .no_proxy()
                .build()
                .unwrap()
        }

        fn cert_url(addr: SocketAddr, path: &str) -> SnsCertUrl {
            SnsCertUrl::unchecked(url::Url::parse(&format!("http://{addr}{path}")).unwrap())
        }

        #[tokio::test]
        async fn reads_a_small_pem() {
            let (addr, _) = raw_server(|_| ok(PEM)).await;
            let pem = sns_verify::fetch_cert_pem(&client(), &cert_url(addr, "/cert.pem")).await;
            assert_eq!(pem.as_deref(), Ok(PEM));
        }

        #[tokio::test]
        async fn refuses_a_redirect_and_does_not_follow_it() {
            let (addr, paths) = raw_server(redirect).await;
            let pem = sns_verify::fetch_cert_pem(&client(), &cert_url(addr, "/cert.pem")).await;
            assert_eq!(pem, Err(StatusCode::BAD_GATEWAY));
            assert_eq!(*paths.lock().unwrap(), ["/cert.pem"]);
        }

        #[tokio::test]
        async fn refuses_an_oversized_body() {
            let (addr, _) = raw_server(|_| {
                let max = usize::try_from(sns_verify::MAX_CERT_BYTES).unwrap();
                ok(&"A".repeat(max + 1))
            })
            .await;
            let pem = sns_verify::fetch_cert_pem(&client(), &cert_url(addr, "/cert.pem")).await;
            assert_eq!(pem, Err(StatusCode::BAD_GATEWAY));
        }

        #[tokio::test]
        async fn accepts_a_body_at_the_size_limit() {
            let (addr, _) = raw_server(|_| {
                let max = usize::try_from(sns_verify::MAX_CERT_BYTES).unwrap();
                ok(&"A".repeat(max))
            })
            .await;
            let pem = sns_verify::fetch_cert_pem(&client(), &cert_url(addr, "/cert.pem")).await;
            let max = usize::try_from(sns_verify::MAX_CERT_BYTES).unwrap();
            assert_eq!(pem.map(|p| p.len()), Ok(max));
        }

        #[tokio::test]
        async fn refuses_a_chunked_body() {
            let (addr, _) = raw_server(|_| {
                "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n\
                 4\r\nAAAA\r\n0\r\n\r\n"
                    .to_string()
            })
            .await;
            let pem = sns_verify::fetch_cert_pem(&client(), &cert_url(addr, "/cert.pem")).await;
            assert_eq!(pem, Err(StatusCode::BAD_GATEWAY));
        }

        #[tokio::test]
        async fn an_error_status_is_transient() {
            let (addr, _) = raw_server(|_| {
                "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\n\
                 Connection: close\r\n\r\n"
                    .to_string()
            })
            .await;
            let pem = sns_verify::fetch_cert_pem(&client(), &cert_url(addr, "/cert.pem")).await;
            assert_eq!(pem, Err(StatusCode::SERVICE_UNAVAILABLE));
        }

        fn subscribe_url(addr: SocketAddr) -> SnsSubscribeUrl {
            SnsSubscribeUrl::unchecked(url::Url::parse(&format!("http://{addr}/confirm")).unwrap())
        }

        #[tokio::test]
        async fn confirm_subscription_returns_ok_on_success() {
            let (addr, _) = raw_server(|_| ok("<ConfirmSubscriptionResponse/>")).await;
            let status = sns_verify::confirm_subscription(&client(), &subscribe_url(addr)).await;
            assert_eq!(status, StatusCode::OK);
        }

        #[tokio::test]
        async fn confirm_subscription_does_not_follow_a_redirect() {
            let (addr, paths) = raw_server(redirect).await;
            let status = sns_verify::confirm_subscription(&client(), &subscribe_url(addr)).await;
            assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
            assert_eq!(*paths.lock().unwrap(), ["/confirm"]);
        }

        #[tokio::test]
        async fn confirm_subscription_fetch_failure_returns_500() {
            // The server closes each connection with no response.
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            tokio::spawn(async move {
                while let Ok((stream, _)) = listener.accept().await {
                    drop(stream);
                }
            });
            let status = sns_verify::confirm_subscription(&client(), &subscribe_url(addr)).await;
            assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        }
    }

    #[cfg(feature = "inbound-ses")]
    #[test]
    fn canonical_string_notification_includes_required_fields() {
        let json = serde_json::json!({
            "Type": "Notification",
            "MessageId": "abc-123",
            "Message": "hello world",
            "Timestamp": "2024-01-01T00:00:00.000Z",
            "TopicArn": "arn:aws:sns:us-east-1:123:MyTopic"
        });
        let result = sns_verify::canonical_string(&json, "Notification").unwrap();
        // Each present field should appear as "FieldName\nvalue\n".
        assert!(result.contains("Message\nhello world\n"));
        assert!(result.contains("MessageId\nabc-123\n"));
        assert!(result.contains("Type\nNotification\n"));
    }

    #[cfg(feature = "inbound-ses")]
    #[test]
    fn canonical_string_unknown_type_returns_none() {
        let json = serde_json::json!({ "Type": "UnknownType" });
        assert!(sns_verify::canonical_string(&json, "UnknownType").is_none());
    }

    #[test]
    fn primary_recipient_returns_none_for_empty_to() {
        let email = InboundEmail {
            from: "a@b.com".to_string(),
            to: vec![],
            cc: vec![],
            subject: String::new(),
            text_body: None,
            html_body: None,
            headers: HashMap::new(),
            attachments: vec![],
            spam_report: None,
            raw: Bytes::new(),
            plus_token: None,
            is_bounce: false,
            bounced_address: None,
            complained_address: None,
        };
        assert!(email.primary_recipient().is_none());
    }

    #[test]
    fn extract_multipart_bodies_headerless_part_treated_as_text_plain() {
        let b = "bnd";
        let body = format!("--{b}\r\nHello headerless\r\n--{b}--\r\n");
        let ct = format!("multipart/mixed; boundary={b}");
        let (text, html, atts) = extract_multipart_bodies(body.as_bytes(), &ct);
        assert_eq!(
            text.as_deref(),
            Some("Hello headerless"),
            "headerless part must become text_body"
        );
        assert!(html.is_none());
        assert!(atts.is_empty());
    }

    #[test]
    fn extract_multipart_bodies_boundary_inside_content_not_split() {
        let b = "abc";
        let body = format!(
            "--{b}\r\nContent-Type: text/plain\r\n\r\nsee --{b} here, not a split\r\n--{b}--\r\n"
        );
        let ct = format!("multipart/mixed; boundary={b}");
        let (text, _html, _atts) = extract_multipart_bodies(body.as_bytes(), &ct);
        assert_eq!(
            text.as_deref(),
            Some("see --abc here, not a split"),
            "mid-line boundary must be treated as content"
        );
    }

    #[test]
    fn extract_multipart_bodies_boundary_prefix_not_split() {
        let b = "abc";
        let body = format!(
            "--{b}\r\nContent-Type: text/plain\r\n\r\nhello\r\n--{b}123\r\nmore content\r\n--{b}--\r\n"
        );
        let ct = format!("multipart/mixed; boundary={b}");
        let (text, _html, _atts) = extract_multipart_bodies(body.as_bytes(), &ct);
        assert_eq!(
            text.as_deref(),
            Some("hello\r\n--abc123\r\nmore content"),
            "boundary prefix followed by non-terminator must not split: {text:?}"
        );
    }

    #[test]
    fn extract_multipart_bodies_attachment_quoted_printable_decoded() {
        let b = "bndqp";
        let body = format!(
            "--{b}\r\n\
             Content-Type: application/octet-stream\r\n\
             Content-Disposition: attachment; filename=\"out.txt\"\r\n\
             Content-Transfer-Encoding: quoted-printable\r\n\
             \r\n\
             Hello=20World\r\n\
             --{b}--\r\n"
        );
        let ct = format!("multipart/mixed; boundary={b}");
        let (_text, _html, atts) = extract_multipart_bodies(body.as_bytes(), &ct);
        assert_eq!(atts.len(), 1);
        // The CRLF before the delimiter belongs to the boundary, so it is not in the data.
        assert_eq!(atts[0].data.as_ref(), b"Hello World");
    }

    #[test]
    fn unfold_mime_headers_drops_crlf_fold() {
        let folded = "Content-Type: text/plain;\r\n charset=utf-8";
        assert_eq!(
            unfold_mime_headers(folded),
            "Content-Type: text/plain; charset=utf-8"
        );
    }

    #[test]
    fn unfold_mime_headers_drops_lf_fold() {
        let folded = "Content-Disposition: form-data;\n name=\"field1\"";
        assert_eq!(
            unfold_mime_headers(folded),
            "Content-Disposition: form-data; name=\"field1\""
        );
    }

    #[test]
    fn extract_multipart_bodies_folded_content_type() {
        let b = "bnd";
        let body = format!(
            "--{b}\r\n\
             Content-Type: text/plain;\r\n charset=utf-8\r\n\
             \r\n\
             Hello\r\n\
             --{b}--\r\n"
        );
        let ct = format!("multipart/mixed; boundary={b}");
        let (text, _, _) = extract_multipart_bodies(body.as_bytes(), &ct);
        assert_eq!(
            text.as_deref(),
            Some("Hello"),
            "folded Content-Type must be unfolded before parsing"
        );
    }

    #[test]
    fn parse_mailgun_form_data_folded_content_disposition() {
        let b = "bnd";
        let body = format!(
            "--{b}\r\n\
             Content-Disposition: form-data;\r\n name=\"field1\"\r\n\
             \r\n\
             hello\r\n\
             --{b}--\r\n"
        );
        let ct = format!("multipart/form-data; boundary={b}");
        let (fields, _) = parse_mailgun_form_data(body.as_bytes(), &ct);
        assert_eq!(
            fields.get("field1").map(String::as_str),
            Some("hello"),
            "folded Content-Disposition must be unfolded before name extraction"
        );
    }

    #[test]
    fn parse_mailgun_form_data_boundary_prefix_not_split() {
        let b = "abc";
        let body = format!(
            "--{b}\r\nContent-Disposition: form-data; name=\"field1\"\r\n\r\nvalue1\r\n\
             --{b}123\r\nextra content\r\n\
             --{b}--\r\n"
        );
        let ct = format!("multipart/form-data; boundary={b}");
        let (fields, _) = parse_mailgun_form_data(body.as_bytes(), &ct);
        assert_eq!(
            fields.get("field1").map(String::as_str),
            Some("value1\r\n--abc123\r\nextra content"),
            "boundary prefix followed by non-terminator must not split the part"
        );
    }

    #[test]
    fn parse_mailgun_form_data_boundary_must_start_at_line() {
        let b = "sep";
        let body = format!(
            "--{b}\r\nContent-Disposition: form-data; name=\"field1\"\r\n\r\nvalue with --{b} inside\r\n\
             --{b}\r\nContent-Disposition: form-data; name=\"field2\"\r\n\r\nvalue2\r\n\
             --{b}--\r\n"
        );
        let ct = format!("multipart/form-data; boundary={b}");
        let (fields, _) = parse_mailgun_form_data(body.as_bytes(), &ct);
        assert_eq!(
            fields.get("field1").map(String::as_str),
            Some("value with --sep inside"),
            "boundary embedded mid-line must not split the part"
        );
        assert_eq!(fields.get("field2").map(String::as_str), Some("value2"),);
    }

    #[test]
    fn rfc5322_single_part_pdf_collected_as_attachment() {
        let pdf_b64 = "JVBERi0xLjA="; // minimal %PDF-1.0 stub, base64-encoded
        let raw = format!(
            "From: sender@example.com\r\nTo: inbox@example.com\r\n\
             Content-Type: application/pdf\r\n\
             Content-Transfer-Encoding: base64\r\n\
             Content-Disposition: attachment; filename=\"doc.pdf\"\r\n\
             \r\n\
             {pdf_b64}\r\n"
        );
        let email = parse_rfc5322(Bytes::from(raw.into_bytes()));
        assert!(
            email.text_body.is_none(),
            "text_body should be empty for attachment"
        );
        assert!(
            email.html_body.is_none(),
            "html_body should be empty for attachment"
        );
        assert_eq!(
            email.attachments.len(),
            1,
            "should have exactly one attachment"
        );
        let att = &email.attachments[0];
        assert_eq!(att.content_type, "application/pdf");
        assert_eq!(att.filename.as_deref(), Some("doc.pdf"));
        assert_eq!(att.data.as_ref(), b"%PDF-1.0");
    }

    #[test]
    fn rfc5322_attachment_filename_with_semicolon() {
        let b64 = base64::engine::general_purpose::STANDARD.encode(b"data");
        let raw = format!(
            "From: s@example.com\r\nTo: r@example.com\r\n\
             Content-Type: application/pdf\r\n\
             Content-Transfer-Encoding: base64\r\n\
             Content-Disposition: attachment; filename=\"Q1;final.pdf\"\r\n\
             \r\n\
             {b64}\r\n"
        );
        let email = parse_rfc5322(Bytes::from(raw.into_bytes()));
        assert_eq!(email.attachments.len(), 1);
        assert_eq!(
            email.attachments[0].filename.as_deref(),
            Some("Q1;final.pdf"),
            "semicolon inside quoted filename must not be treated as a parameter separator"
        );
    }

    #[test]
    fn rfc5322_attachment_qp_binary_not_corrupted() {
        let raw = "From: s@example.com\r\nTo: r@example.com\r\n\
                   Content-Type: application/octet-stream\r\n\
                   Content-Transfer-Encoding: quoted-printable\r\n\
                   Content-Disposition: attachment; filename=\"bin.dat\"\r\n\
                   \r\n\
                   =FF=80\r\n";
        let email = parse_rfc5322(Bytes::from_static(raw.as_bytes()));
        assert_eq!(email.attachments.len(), 1);
        let data = &email.attachments[0].data;
        assert_eq!(
            data.as_ref(),
            b"\xFF\x80\r\n",
            "non-UTF-8 QP bytes must not be corrupted by UTF-8 replacement"
        );
    }

    #[test]
    fn rfc5322_single_part_attachment_qp_decoded() {
        let raw = "From: s@example.com\r\nTo: r@example.com\r\n\
                   Content-Type: application/octet-stream\r\n\
                   Content-Transfer-Encoding: quoted-printable\r\n\
                   Content-Disposition: attachment; filename=\"hello.txt\"\r\n\
                   \r\n\
                   Hello=20World\r\n";
        let email = parse_rfc5322(Bytes::from_static(raw.as_bytes()));
        assert!(email.text_body.is_none());
        assert!(email.html_body.is_none());
        assert_eq!(email.attachments.len(), 1);
        let att = &email.attachments[0];
        assert_eq!(att.filename.as_deref(), Some("hello.txt"));
        // The QP-decoded body retains the trailing CRLF from the message line.
        let decoded = std::str::from_utf8(att.data.as_ref()).unwrap_or("<non-utf8>");
        assert_eq!(
            decoded.trim_end_matches(['\r', '\n']),
            "Hello World",
            "QP-encoded attachment must be decoded: got {decoded:?}"
        );
    }

    #[test]
    fn parse_mailgun_form_data_preserves_filename_casing() {
        // Parameter values are case-sensitive (RFC 2183 §2).
        let b = "bound";
        let body = format!(
            "--{b}\r\n\
             Content-Disposition: form-data; name=\"upload\"; filename=\"Q1-Report.PDF\"\r\n\
             Content-Type: application/pdf\r\n\
             \r\n\
             %PDF\r\n\
             --{b}--\r\n"
        );
        let ct = format!("multipart/form-data; boundary={b}");
        let (_, files) = parse_mailgun_form_data(body.as_bytes(), &ct);
        assert_eq!(files.len(), 1);
        assert_eq!(
            files[0].filename.as_deref(),
            Some("Q1-Report.PDF"),
            "original filename casing must be preserved"
        );
    }

    #[test]
    fn parse_ses_notification_preserves_envelope_recipient_casing() {
        // `extract_token` needs the original casing to recover the plus-address token.
        let msg_json = serde_json::json!({
            "content": "From: sender@example.com\r\nTo: support@example.com\r\nSubject: hi\r\n\r\nbody",
            "mail": {
                "destination": ["Replies+ABC@app.example"]
            }
        });
        let sns = serde_json::json!({
            "Type": "Notification",
            "Message": msg_json.to_string()
        });
        let result = parse_ses(&Bytes::from(sns.to_string()));
        let email = match result.unwrap() {
            SnsParseResult::Email(e) => *e,
            other @ SnsParseResult::SubscriptionConfirmation { .. } => {
                panic!("expected Email, got {other:?}")
            }
        };
        assert!(
            email.to.iter().any(|a| a == "Replies+ABC@app.example"),
            "original casing must be preserved; got: {:?}",
            email.to
        );
    }

    // ── Hostile-MIME hardening (issue #1611) ─────────────────────────────────

    /// Build a `multipart/*` bomb nested `depth` levels deep.
    ///
    /// Each level costs ~55 bytes, so a 50 MB request body (the route's
    /// `DefaultBodyLimit`) buys roughly a million levels of recursion.
    fn nested_multipart_bomb(depth: usize) -> Vec<u8> {
        use std::fmt::Write as _;

        let mut raw = String::new();
        raw.push_str("From: a@b.example\r\nSubject: nest\r\n");
        raw.push_str("Content-Type: multipart/mixed; boundary=\"b0\"\r\n\r\n");
        for i in 0..depth {
            let next = i + 1;
            let _ = write!(
                raw,
                "--b{i}\r\nContent-Type: multipart/mixed; boundary=\"b{next}\"\r\n\r\n"
            );
        }
        let _ = write!(
            raw,
            "--b{depth}\r\nContent-Type: text/plain\r\n\r\ninnermost\r\n"
        );
        raw.into_bytes()
    }

    #[test]
    fn deeply_nested_multipart_does_not_overflow_the_stack() {
        // Unbounded recursion would let an unauthenticated request abort the process. The
        // small stack proves the parser is depth-capped.
        let raw = nested_multipart_bomb(5_000);
        let handle = std::thread::Builder::new()
            .stack_size(256 * 1024)
            .spawn(move || {
                let email = parse_rfc5322(Bytes::from(raw));
                // Never silently drop the message: the capped subtree survives
                // as an opaque attachment (or as a body).
                email.attachments.len() + usize::from(email.text_body.is_some())
            })
            .expect("spawn parser thread");
        let kept = handle
            .join()
            .expect("deeply nested multipart must not overflow the stack");
        assert!(kept > 0, "capped MIME subtree must not be dropped silently");
    }

    #[test]
    fn extract_boundary_rejects_over_length_boundary() {
        // RFC 2046 §5.1.1 caps a boundary at 70 characters; a longer value falls back to the
        // single-part path.
        let long = "a".repeat(71);
        let ct = format!("multipart/mixed; boundary=\"{long}\"");
        assert_eq!(extract_boundary(&ct), None);

        let body = format!("--{long}\r\nContent-Type: text/plain\r\n\r\nhi\r\n--{long}--\r\n");
        let (text, html, atts) = extract_multipart_bodies(body.as_bytes(), &ct);
        assert_eq!(
            text.as_deref(),
            Some(body.as_str()),
            "over-length boundary must take the no-boundary fallback"
        );
        assert!(html.is_none());
        assert!(atts.is_empty());
    }

    #[test]
    fn extract_boundary_accepts_exactly_seventy_chars() {
        let max = "b".repeat(70);
        let ct = format!("multipart/mixed; boundary=\"{max}\"");
        assert_eq!(extract_boundary(&ct).as_deref(), Some(max.as_str()));
    }

    #[test]
    fn extract_boundary_rejects_empty_boundary() {
        // An empty boundary would match at every position.
        assert_eq!(extract_boundary("multipart/mixed; boundary=\"\""), None);
        assert_eq!(extract_boundary("multipart/mixed; boundary="), None);
        assert_eq!(extract_boundary("multipart/mixed; boundary=  "), None);

        let (text, _, atts) =
            extract_multipart_bodies(b"whatever", "multipart/mixed; boundary=\"\"");
        assert_eq!(text.as_deref(), Some("whatever"));
        assert!(atts.is_empty());
    }

    #[test]
    fn extract_boundary_rejects_whitespace_only_and_trailing_space_boundary() {
        // RFC 2046 §5.1.1: the last boundary character must be `bcharsnospace`, so an
        // all-whitespace or trailing-whitespace boundary is invalid.
        assert_eq!(extract_boundary("multipart/mixed; boundary=\" \""), None);
        assert_eq!(extract_boundary("multipart/mixed; boundary=\"ab \""), None);
        assert_eq!(extract_boundary("multipart/mixed; boundary=\"ab\t\""), None);
        // A boundary with interior (non-trailing) whitespace is still legal.
        assert_eq!(
            extract_boundary("multipart/mixed; boundary=\"a b\"").as_deref(),
            Some("a b")
        );
    }

    #[test]
    fn extract_boundary_validates_the_first_parameter_not_a_later_fallback() {
        // Conformant parsers take the first `boundary` parameter. Falling through to a later
        // one would split the message on a different delimiter than an upstream scanner
        // does (content smuggling).
        let over_len = "A".repeat(MAX_BOUNDARY_LEN + 1);
        assert_eq!(
            extract_boundary(&format!(
                "multipart/mixed; boundary=\"{over_len}\"; boundary=ok"
            )),
            None,
            "must reject on the first (invalid) boundary, not adopt the later 'ok'"
        );
        assert_eq!(
            extract_boundary("multipart/mixed; boundary=first; boundary=second").as_deref(),
            Some("first")
        );
    }

    #[test]
    fn mime_param_preserves_utf8_in_quoted_value() {
        // A byte-wise cast would Latin-1-decode UTF-8, turning `café.pdf` into `cafÃ©.pdf`.
        assert_eq!(
            mime_param("attachment; filename=\"café.pdf\"", "filename").as_deref(),
            Some("café.pdf")
        );
        assert_eq!(
            mime_param("attachment; filename=\"🚀 launch.png\"", "filename").as_deref(),
            Some("🚀 launch.png")
        );
        assert_eq!(
            mime_param("attachment; filename=café.pdf", "filename").as_deref(),
            Some("café.pdf")
        );
    }

    #[test]
    fn mime_param_keeps_quoted_semicolon_and_backslash_escapes() {
        assert_eq!(
            mime_param("attachment; filename=\"Q1;final.pdf\"", "filename").as_deref(),
            Some("Q1;final.pdf")
        );
        assert_eq!(
            mime_param("attachment; filename=\"a\\\"b.pdf\"", "filename").as_deref(),
            Some("a\"b.pdf")
        );
    }

    // ── Characterization: byte-cursor decoders ───────────────────────────────

    #[test]
    fn decode_quoted_printable_bytes_edge_cases() {
        let cases: &[(&str, &[u8], &[u8])] = &[
            ("lone `=` at EOF", b"=", b"="),
            ("`=` + one hex digit at EOF", b"=4", b"=4"),
            ("complete hex escape", b"=41", b"A"),
            ("lowercase hex escape", b"=6a", b"j"),
            ("soft break LF", b"a=\nb", b"ab"),
            ("soft break CRLF", b"a=\r\nb", b"ab"),
            ("soft break lone CR", b"a=\rb", b"ab"),
            ("soft break CR at EOF", b"a=\r", b"a"),
            ("non-hex after `=`", b"=ZZ", b"=ZZ"),
            ("half-hex after `=`", b"=4Z", b"=4Z"),
            ("trailing `=` after text", b"abc=", b"abc="),
            ("no escapes at all", b"plain text", b"plain text"),
            ("empty input", b"", b""),
            (
                "binary bytes round-trip",
                b"=00=FF=80=7F",
                b"\x00\xff\x80\x7f",
            ),
            ("escape then literal", b"=41=", b"A="),
        ];
        for (name, input, expected) in cases {
            assert_eq!(
                decode_quoted_printable_bytes(input).as_slice(),
                *expected,
                "quoted-printable case: {name}"
            );
        }
    }

    #[test]
    fn decode_rfc2047_q_edge_cases() {
        let cases: &[(&str, &[u8], &[u8])] = &[
            ("underscore is space", b"a_b", b"a b"),
            ("hex escape", b"=41", b"A"),
            ("`=` + one hex digit at EOF", b"=4", b"=4"),
            ("lone `=` at EOF", b"=", b"="),
            ("non-hex after `=`", b"=ZZ", b"=ZZ"),
            // Unlike the body decoder, Q-encoding has no soft line breaks.
            ("no soft line break", b"=\n", b"=\n"),
            ("empty input", b"", b""),
        ];
        for (name, input, expected) in cases {
            assert_eq!(
                decode_rfc2047_q(input).as_slice(),
                *expected,
                "rfc2047-Q case: {name}"
            );
        }
    }

    #[test]
    fn decode_rfc2047_truncated_words_pass_through_verbatim() {
        for input in ["=?", "=?utf-8?", "=?utf-8?B?", "=?utf-8?B?QQ"] {
            assert_eq!(decode_rfc2047(input), input, "truncated word: {input}");
        }
        assert_eq!(decode_rfc2047("=?utf-8?B?QQ==?="), "A");
        assert_eq!(decode_rfc2047("Re: =?utf-8?Q?caf=C3=A9?="), "Re: café");
    }

    // ── Characterization: address helpers ────────────────────────────────────

    #[test]
    fn split_address_uses_the_last_at_sign() {
        assert_eq!(split_address("a@b@c"), Some(("a@b", "c")));
        assert_eq!(split_address("\"x@y\"@z"), Some(("\"x@y\"", "z")));
        assert_eq!(split_address("@"), Some(("", "")));
        assert_eq!(split_address("nodomain"), None);
        assert_eq!(split_address(""), None);
    }

    #[test]
    fn local_part_is_everything_before_the_last_at_sign() {
        assert_eq!(local_part("a@b@c"), "a@b");
        assert_eq!(local_part("user@example.com"), "user");
        assert_eq!(local_part("nodomain"), "nodomain");
        assert_eq!(local_part(""), "");
    }

    #[test]
    fn extract_addr_spec_searches_for_the_angle_close_after_the_open() {
        assert_eq!(extract_addr_spec("Support <s@c.com>"), "s@c.com");
        assert_eq!(extract_addr_spec("<s@c.com>"), "s@c.com");
        assert_eq!(extract_addr_spec("s@c.com"), "s@c.com");
        assert_eq!(extract_addr_spec("<>"), "");
        // No closing `>` at all — the whole (trimmed) input is the addr-spec.
        assert_eq!(extract_addr_spec("<a@b"), "<a@b");
        // The `>` is only searched for *after* the first `<`.
        assert_eq!(extract_addr_spec(">bogus< <real@d.com>"), "<real@d.com");
    }

    // ── Robustness: hostile MIME must never panic ────────────────────────────

    #[test]
    fn malformed_mime_inputs_never_panic() {
        let cases: &[(&str, &[u8])] = &[
            ("empty body", b""),
            ("bare CRLFCRLF", b"\r\n\r\n"),
            ("bare LFLF", b"\n\n"),
            ("header block with no colon", b"not-a-header\r\n\r\nbody"),
            ("line that is only a colon", b":\r\n\r\nbody"),
            (
                "continuation line first",
                b" folded first\r\nTo: a@b.c\r\n\r\nbody",
            ),
            ("fold as last thing in block", b"To: a@b.c\r\n \r\n\r\nbody"),
            ("non-UTF8 bytes in headers", b"Subject: \xff\xfe\r\n\r\nbody"),
            (
                "boundary with nothing after it",
                b"Content-Type: multipart/mixed; boundary=b\r\n\r\n--b",
            ),
            (
                "truncated mid-boundary",
                b"Content-Type: multipart/mixed; boundary=abcdef\r\n\r\n--abc",
            ),
            (
                "empty boundary",
                b"Content-Type: multipart/mixed; boundary=\"\"\r\n\r\n--\r\nx",
            ),
            (
                "zero-length part body",
                b"Content-Type: multipart/mixed; boundary=b\r\n\r\n--b\r\n\r\n\r\n--b--\r\n",
            ),
            (
                "part with no blank-line terminator",
                b"Content-Type: multipart/mixed; boundary=b\r\n\r\n--b\r\nContent-Type: text/plain\r\n--b--\r\n",
            ),
            (
                "inner part declares the outer boundary",
                b"Content-Type: multipart/mixed; boundary=b\r\n\r\n--b\r\nContent-Type: multipart/mixed; boundary=b\r\n\r\n--b\r\n\r\nx\r\n--b--\r\n",
            ),
            (
                "base64 truncations",
                b"Content-Transfer-Encoding: base64\r\nContent-Type: text/plain\r\n\r\n==\nA\nA===\nAB=C",
            ),
            (
                "quoted-printable truncations",
                b"Content-Transfer-Encoding: quoted-printable\r\nContent-Type: text/plain\r\n\r\n=\n=4\n=ZZ\n=",
            ),
            (
                "rfc2047 truncations in subject",
                b"Subject: =? =?utf-8? =?utf-8?B? =?utf-8?B?QQ\r\n\r\nbody",
            ),
            (
                "unterminated quote in filename",
                b"Content-Type: application/pdf\r\nContent-Disposition: attachment; filename=\"oops\r\n\r\n%PDF",
            ),
            (
                "trailing backslash at EOF in filename",
                b"Content-Disposition: attachment; filename=\"a\\",
            ),
            ("non-UTF8 body bytes", b"Content-Type: text/plain\r\n\r\n\xff\xfe\x00\x80"),
        ];

        for (name, raw) in cases {
            let email = parse_rfc5322(Bytes::from_static(raw));
            let _ = (
                email.from.len(),
                email.to.len(),
                email.subject.len(),
                email.text_body.is_some(),
                email.html_body.is_some(),
                email.attachments.len(),
                email.headers.len(),
            );
            assert!(!name.is_empty());
        }

        // 500 `;` separators in a Content-Disposition header.
        let many = format!("attachment{}; filename=\"x.bin\"", ";".repeat(500));
        assert_eq!(mime_param(&many, "filename").as_deref(), Some("x.bin"));
    }

    // ── Property-based invariants ────────────────────────────────────────────

    use proptest::prelude::*;

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]

        /// `parse_rfc5322` is reachable unauthenticated on the generic route,
        /// so arbitrary bytes must never panic it.
        #[test]
        fn parse_rfc5322_never_panics(raw in prop::collection::vec(any::<u8>(), 0..8192)) {
            let _email = parse_rfc5322(Bytes::from(raw));
        }

        /// Arbitrary header values and parameter names must never panic
        /// `mime_param`, including at multi-byte character boundaries.
        #[test]
        fn mime_param_never_panics(header in ".*", name in "[a-z]{1,12}") {
            let _ = mime_param(&header, &name);
        }

        /// Arbitrary bodies and `Content-Type` values must never panic the
        /// multipart splitter (and must always terminate).
        #[test]
        fn extract_multipart_bodies_never_panics(
            body in prop::collection::vec(any::<u8>(), 0..2048),
            content_type in ".*",
        ) {
            let _ = extract_multipart_bodies(&body, &content_type);
        }

        /// The quoted-printable decoder must never panic on arbitrary bytes.
        #[test]
        fn decode_quoted_printable_bytes_never_panics(
            input in prop::collection::vec(any::<u8>(), 0..1024),
        ) {
            let _ = decode_quoted_printable_bytes(&input);
            let _ = decode_rfc2047_q(&input);
        }

        /// A `find_subslice` hit is always a complete in-bounds match, which is
        /// what every caller relies on when slicing at `p + needle.len()`.
        #[test]
        fn find_subslice_result_is_in_bounds(
            hay in prop::collection::vec(any::<u8>(), 0..512),
            needle in prop::collection::vec(any::<u8>(), 0..16),
        ) {
            if let Some(p) = find_subslice(&hay, &needle) {
                prop_assert!(p + needle.len() <= hay.len());
                prop_assert_eq!(&hay[p..p + needle.len()], needle.as_slice());
            }
        }

        /// Nesting depth is capped, so no input can recurse the parser to death.
        #[test]
        fn nested_multipart_depth_is_capped(depth in 0usize..64) {
            let raw = nested_multipart_bomb(depth);
            let email = parse_rfc5322(Bytes::from(raw));
            prop_assert!(
                email.text_body.is_some() || !email.attachments.is_empty(),
                "the innermost part must survive as a body or an attachment"
            );
        }
    }
}
