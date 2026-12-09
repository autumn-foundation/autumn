//! Alert, `OAuth2` and mail unsubscribe checks.

use super::types::{CheckResult, CheckStatus};

/// Check that an operator-alert destination is configured (issue #1610).
///
/// Operator alerts (dead-lettered jobs, Down health indicators, 5xx-rate
/// spikes, scheduled-task failures) are only delivered when an `[alerts]`
/// destination — an operator `email` and/or a `webhook_url` — is configured.
///
/// An `email` destination only counts when a *usable* `[mail] transport` can
/// actually send: the runtime (`alerts::install_from_config`) refuses to
/// register a `MailAlertChannel` when `mailer.is_disabled()` (the disabled
/// transport, which is the default outside dev), so an email paired with a
/// disabled transport delivers nothing. `mail_transport_usable` mirrors that —
/// it is `false` when the effective merged `[mail] transport` resolves to
/// `disabled`. The webhook path is independent of the mailer.
///
/// An `email` destination ALSO needs a mail `from` address for transports that
/// build a real RFC 5322 message: the runtime's alert mail
/// (`MailAlertChannel`) sets no per-message `from`, so it falls back to the
/// mailer default (`[mail] from`). Under `transport = "smtp"` with no `[mail]
/// from`, delivery fails in `lettre_message` with "mail from address is
/// required" — so an SMTP email with no `from` is not a working destination.
/// `transport_requires_from` mirrors which transports actually enforce this:
/// only `smtp` (the `log` and `file` transports render `from` only when present
/// and deliver without it; `disabled` is already not usable). `mail_from` is the
/// effective merged `[mail] from` (empty string when unset); for SMTP it must be
/// both non-empty AND a valid lettre mailbox — the runtime parses it at boot
/// (`MailerBuilder::build`) and refuses to start on an unparsable sender, so a
/// present-but-invalid value is not a working destination.
///
/// The `[alerts] enabled` master switch is honoured up front: when alerting is
/// disabled the runtime (`alerts::install_from_config`) returns BEFORE
/// installing any `Alerter`, so NO operator alerts are delivered regardless of a
/// configured destination. In production that earns a dedicated warning (a
/// deploy running blind), distinct from the "no destination" one; outside
/// production it stays lenient like the rest of this check.
///
/// - **Production** (`is_production = true`): warns when alerting is disabled, or
///   when no usable destination is configured, so a deploy does not run silently
///   blind to its own failures. An email whose mail transport is disabled — or
///   whose SMTP transport has no `[mail] from` — gets a dedicated, clearer
///   warning rather than the generic "no destination" one.
/// - **Dev/test**: passes quietly (alerts are optional locally).
///
/// The returned check name is `"alert_destination"`.
/// Dedicated production warning for an email destination on an SMTP transport
/// with no `[mail] from`: the runtime's alert mail carries no per-message
/// `from`, so `lettre_message` fails with "mail from address is required" and
/// nothing is delivered. Distinct from the disabled-transport and no-destination
/// warnings. Extracted so [`check_alert_destination_impl`] stays under the
/// line-count lint.
pub(super) fn alert_email_from_missing_warning() -> CheckResult {
    CheckResult {
        name: "alert_destination",
        status: CheckStatus::Warn,
        detail: Some(
            "an operator alert email is configured but `[mail] from` is not set, so SMTP \
             delivery will fail; the runtime's alert mail carries no per-message from and \
             the mailer has no default from address to fall back to"
                .into(),
        ),
        hint: Some(
            "Set [mail] from (or AUTUMN_MAIL__FROM) to a sender address like \
             alerts@example.com, or configure a signed webhook ([alerts] webhook_url + \
             webhook_secret). See docs/guide/operator-alerts.md",
        ),
    }
}

/// Dedicated production warning for a present-but-syntactically-invalid `[mail]
/// from` on an SMTP transport: the runtime parses `[mail] from` at boot
/// (`MailerBuilder::build` runs `parse_mailbox`), so an unparsable value like
/// `not-a-mailbox` aborts startup outright — and even before that the alert mail
/// (which carries no per-message `from` and falls back to this default) would
/// fail EVERY send with an invalid-address error. Distinct from the
/// missing-`from`, disabled-transport, invalid-email, and no-destination
/// warnings, and it names the offending value. Validity is checked with the SAME
/// lettre `Mailbox` parser the runtime uses (`is_valid_alert_mailbox_doctor`).
/// Extracted so [`check_alert_destination_impl`] stays under the line-count lint.
pub(super) fn alert_email_from_invalid_warning(from: &str) -> CheckResult {
    CheckResult {
        name: "alert_destination",
        status: CheckStatus::Warn,
        detail: Some(format!(
            "`[mail] from` (\"{from}\") is not a valid email address, so SMTP alert \
             delivery will fail; the runtime parses it at boot and refuses to start on \
             an unparsable sender, and the alert mail has no other `from` to fall back to"
        )),
        hint: Some(
            "Set [mail] from (or AUTUMN_MAIL__FROM) to a valid sender address like \
             alerts@example.com, or configure a signed webhook ([alerts] webhook_url + \
             webhook_secret). See docs/guide/operator-alerts.md",
        ),
    }
}

/// Dedicated production warning for a present-but-syntactically-invalid
/// `[alerts] email`: lettre parses the recipient only at send time (in
/// `lettre_message`, not at `Mail::builder().to(...)`), so an unparsable
/// address like `not-an-address` passes every earlier gate yet fails EVERY
/// alert delivery at runtime with `MailError::InvalidAddress`. Distinct from
/// the disabled-transport, missing-`from`, and no-destination warnings.
pub(super) fn alert_email_invalid_warning(email: &str) -> CheckResult {
    CheckResult {
        name: "alert_destination",
        status: CheckStatus::Warn,
        detail: Some(format!(
            "`[alerts] email` (\"{email}\") is not a valid email address, so alert delivery \
             will fail; the runtime parses the recipient only when sending and rejects it \
             with an invalid-address error, delivering nothing"
        )),
        hint: Some(
            "Set [alerts] email (or AUTUMN_ALERTS__EMAIL) to a valid address like \
             alerts@example.com, or configure a signed webhook ([alerts] webhook_url + \
             webhook_secret). See docs/guide/operator-alerts.md",
        ),
    }
}

/// Dedicated production warning for a present-but-non-absolute `[alerts]
/// webhook_url`: the runtime's HTTP client (`http_client::Client::build_request`)
/// dispatches a URL verbatim only when it starts with `http://` or `https://`,
/// otherwise treating it as a path to join onto a base-url alias the alert
/// webhook never has — so a relative value like `hooks.example/x` fails EVERY
/// signed POST. Distinct from the missing-secret, invalid-email, and
/// no-destination warnings, and it names the offending value.
pub(super) fn alert_webhook_url_invalid_warning(url: &str) -> CheckResult {
    CheckResult {
        name: "alert_destination",
        status: CheckStatus::Warn,
        detail: Some(format!(
            "`[alerts] webhook_url` (\"{url}\") is not an absolute http(s) URL, so alert \
             delivery will fail; the runtime's HTTP client only sends a URL starting with \
             http:// or https://, and a relative value has no base URL to resolve against, so \
             every signed webhook POST fails to send"
        )),
        hint: Some(
            "Set [alerts] webhook_url (or AUTUMN_ALERTS__WEBHOOK_URL) to an absolute URL like \
             https://alerts.example.com/hooks/autumn, or configure an email destination \
             ([alerts] email). See docs/guide/operator-alerts.md",
        ),
    }
}

/// Resolve the production result when no `[alerts]` email/webhook destination is
/// configured and no earlier value-validation warning fired.
///
/// When `custom_channel` is true the operator has DECLARED, via `[alerts]
/// custom_channel = true` (or `AUTUMN_ALERTS__CUSTOM_CHANNEL`), that they register
/// an alert channel in code with `AppBuilder::with_alert_channel`. The runtime
/// installs code-registered channels regardless, so the destination is treated as
/// present and the check passes — the sanctioned way to satisfy `autumn doctor
/// --strict` for a code-only alert setup. Otherwise there is genuinely nowhere to
/// deliver, so it warns and points at the flag. This runs AFTER every
/// value-validation warning, so `custom_channel` only suppresses the pure "no
/// destination configured" fall-through, never a broken *configured* destination.
/// Extracted so [`check_alert_destination_impl`] stays under the line-count lint.
pub(super) fn alert_no_destination_in_production(custom_channel: bool) -> CheckResult {
    if custom_channel {
        return CheckResult {
            name: "alert_destination",
            status: CheckStatus::Pass,
            detail: Some(
                "no [alerts] email/webhook destination configured, but [alerts] \
                 custom_channel = true declares a code-registered alert channel \
                 (AppBuilder::with_alert_channel), which the runtime installs regardless"
                    .into(),
            ),
            hint: None,
        };
    }
    CheckResult {
        name: "alert_destination",
        status: CheckStatus::Warn,
        detail: Some(
            "no operator alert destination found in [alerts] config (email or webhook) in \
             production; if your app registers an alert channel in code via \
             AppBuilder::with_alert_channel, set [alerts] custom_channel = true (or \
             AUTUMN_ALERTS__CUSTOM_CHANNEL=true) to declare that and silence this warning \
             (doctor is a config-only checker and cannot see code-registered channels); \
             otherwise failure conditions (dead-lettered jobs, Down health indicators, 5xx \
             spikes, scheduled-task failures) will not be delivered anywhere"
                .into(),
        ),
        hint: Some(
            "Set [alerts] email and/or webhook_url (or AUTUMN_ALERTS__EMAIL / \
             AUTUMN_ALERTS__WEBHOOK_URL); or if you register a channel in code, set [alerts] \
             custom_channel = true. See docs/guide/operator-alerts.md",
        ),
    }
}

/// Dedicated production warning for the `[alerts] enabled = false` master switch:
/// the runtime (`alerts::install_from_config`) returns BEFORE installing any
/// `Alerter`, so NO operator alerts are delivered regardless of a configured
/// destination. Mentions the (otherwise valid) destination when one is present so
/// the operator understands the deploy is blind despite it. Extracted so
/// [`check_alert_destination_impl`] stays under the line-count lint.
pub(super) fn alert_disabled_in_production_warning(has_destination: bool) -> CheckResult {
    let detail = if has_destination {
        "alerting is disabled ([alerts] enabled = false) in production, so no operator \
         alerts will be delivered — even though a destination is configured"
    } else {
        "alerting is disabled ([alerts] enabled = false) in production, so no operator \
         alerts will be delivered"
    };
    CheckResult {
        name: "alert_destination",
        status: CheckStatus::Warn,
        detail: Some(detail.into()),
        hint: Some(
            "Set [alerts] enabled = true (or AUTUMN_ALERTS__ENABLED=true) to deliver \
             operator alerts, or remove the setting (it defaults to enabled). See \
             docs/guide/operator-alerts.md",
        ),
    }
}

// Each boolean gates a distinct branch; enums would obscure the destination logic.
// `webhook_configured` already requires an absolute URL and a signing secret; the raw
// `webhook_url` is only named in a warning. A native transport (PagerDuty, Slack, Discord) counts
// as a destination, as in the runtime's `AlertConfig::has_destination`;
// `check_alert_transports_impl` validates it separately.
#[allow(clippy::fn_params_excessive_bools, clippy::too_many_arguments)]
pub fn check_alert_destination_impl(
    alerts_enabled: bool,
    email: &str,
    webhook_configured: bool,
    webhook_url: &str,
    mail_transport_usable: bool,
    is_production: bool,
    mail_from: &str,
    transport_requires_from: bool,
    custom_channel: bool,
    native_transport_configured: bool,
) -> CheckResult {
    // lettre parses the recipient only at send time, so an unparsable `[alerts] email` passes boot
    // and then fails every delivery. Validate with the runtime's lettre parser, not
    // `is_valid_mailto_address_doctor`: the runtime hands the value verbatim to
    // `Mail::builder().to(...)`, so a `mailto:` URI fails too.
    let email_trimmed = email.trim();
    let email_configured = !email_trimmed.is_empty();
    let email_valid = email_configured && is_valid_alert_mailbox_doctor(email_trimmed);

    // SMTP needs a valid `[mail] from`: the alert mail sets no per-message `from`, and the runtime
    // parses the default at boot (`MailerBuilder::build`) and aborts on an invalid one.
    let mail_from_trimmed = mail_from.trim();
    let mail_from_present = !mail_from_trimmed.is_empty();
    let mail_from_valid = mail_from_present && is_valid_alert_mailbox_doctor(mail_from_trimmed);

    // `log`/`file` transports deliver without a `from`.
    let email_from_ok = mail_from_valid || !transport_requires_from;
    let email_destination = email_valid && mail_transport_usable && email_from_ok;

    // `enabled = false` installs no alerter, so a configured destination is inert: check this
    // before the destination gate.
    if !alerts_enabled {
        if is_production {
            return alert_disabled_in_production_warning(
                email_destination || webhook_configured || native_transport_configured,
            );
        }
        return CheckResult {
            name: "alert_destination",
            status: CheckStatus::Pass,
            detail: Some(
                "operator alerting is disabled ([alerts] enabled = false) (optional outside \
                 production)"
                    .into(),
            ),
            hint: None,
        };
    }
    if email_destination || webhook_configured || native_transport_configured {
        return CheckResult {
            name: "alert_destination",
            status: CheckStatus::Pass,
            detail: Some("operator alert destination configured".into()),
            hint: None,
        };
    }
    if is_production {
        // First: a malformed address is unusable whatever the transport or `from`.
        if email_configured && !email_valid {
            return alert_email_invalid_warning(email_trimmed);
        }
        if email_configured
            && mail_transport_usable
            && transport_requires_from
            && !mail_from_present
        {
            return alert_email_from_missing_warning();
        }
        if email_configured
            && mail_transport_usable
            && transport_requires_from
            && mail_from_present
            && !mail_from_valid
        {
            return alert_email_from_invalid_warning(mail_from_trimmed);
        }
        if email_configured && !mail_transport_usable {
            return CheckResult {
                name: "alert_destination",
                status: CheckStatus::Warn,
                detail: Some(
                    "an operator alert email is configured but [mail] transport is disabled, so \
                     no email alerts will be delivered; the runtime installs no email alert \
                     channel when the mailer is disabled"
                        .into(),
                ),
                hint: Some(
                    "Set [mail] transport to a real backend (smtp/log/file) or configure a signed \
                     webhook ([alerts] webhook_url + webhook_secret). See \
                     docs/guide/operator-alerts.md",
                ),
            };
        }
        // The HTTP client dispatches only `http://`/`https://` URLs and an alert webhook has no base
        // URL to join a relative one onto, so every POST would fail.
        let webhook_url_trimmed = webhook_url.trim();
        if !webhook_url_trimmed.is_empty() && !is_absolute_http_url_doctor(webhook_url_trimmed) {
            return alert_webhook_url_invalid_warning(webhook_url_trimmed);
        }
        // Passes only if `[alerts] custom_channel = true` declares a code-registered channel.
        alert_no_destination_in_production(custom_channel)
    } else {
        CheckResult {
            name: "alert_destination",
            status: CheckStatus::Pass,
            detail: Some(
                "no operator alert destination configured (optional outside production)".into(),
            ),
            hint: None,
        }
    }
}

/// Whether `url` is a non-empty ABSOLUTE `https` URL with a host — the form the
/// Slack and Discord webhook endpoints require. Slack and Discord only expose
/// `https` webhook endpoints, so a plaintext `http://` (or relative) value will
/// not deliver. Stricter than [`is_absolute_http_url_doctor`], which also accepts
/// `http://`.
pub(super) fn is_absolute_https_url_doctor(url: &str) -> bool {
    url.starts_with("https://")
        && ::url::Url::parse(url)
            .ok()
            .and_then(|parsed| parsed.host_str().map(|h| !h.is_empty()))
            .unwrap_or(false)
}

/// Check that configured native alert transports (`PagerDuty` / Slack / Discord,
/// issue #1630) carry the config values they need to deliver.
///
/// Mirrors the runtime `alerts::native_transport_channels`, which registers a
/// transport only when its required config is usable and otherwise skips it with
/// a warning:
/// - **`PagerDuty`** needs a non-blank `pagerduty_routing_key`; a
///   `pagerduty_routing_key` containing embedded whitespace is malformed (a
///   copy-paste error), and a set-but-non-absolute `pagerduty_url` override is
///   never dispatched by the SSRF-hardened HTTP client. A `pagerduty_url` set
///   with no routing key configures nothing.
/// - **Slack / Discord** need an absolute `https` webhook URL: the HTTP client
///   cannot dispatch a relative value, and both providers only expose `https`
///   endpoints, so a plaintext `http://` URL will not deliver.
///
/// Production warns on any of the above; dev/test passes quietly (these
/// transports are optional locally). Returns the first problem found so the
/// operator gets one actionable message. The returned check name is
/// `"alert_transports"`.
#[must_use]
pub fn check_alert_transports_impl(
    pagerduty_routing_key: &str,
    pagerduty_url: &str,
    slack_webhook_url: &str,
    discord_webhook_url: &str,
    is_production: bool,
) -> CheckResult {
    const NAME: &str = "alert_transports";
    let pd_key = pagerduty_routing_key.trim();
    let pd_url = pagerduty_url.trim();
    let slack = slack_webhook_url.trim();
    let discord = discord_webhook_url.trim();

    let pass = |detail: &str| CheckResult {
        name: NAME,
        status: CheckStatus::Pass,
        detail: Some(detail.to_owned()),
        hint: None,
    };
    let warn = |detail: String, hint: &'static str| CheckResult {
        name: NAME,
        status: CheckStatus::Warn,
        detail: Some(detail),
        hint: Some(hint),
    };

    let configured =
        !pd_key.is_empty() || !pd_url.is_empty() || !slack.is_empty() || !discord.is_empty();
    if !is_production {
        return pass(if configured {
            "native alert transports configured (validated in production mode)"
        } else {
            "no native alert transports configured (optional outside production)"
        });
    }

    // PagerDuty: routing key must be present and well-formed; the URL override,
    // when set, must be absolute; a URL with no routing key delivers nothing.
    if !pd_key.is_empty() && pd_key.contains(char::is_whitespace) {
        return warn(
            format!(
                "`[alerts] pagerduty_routing_key` (\"{pd_key}\") contains whitespace, so it is a \
                 malformed Events API v2 routing key and PagerDuty will reject the event"
            ),
            "Set [alerts] pagerduty_routing_key (or AUTUMN_ALERTS__PAGERDUTY_ROUTING_KEY) to your \
             integration's routing key with no surrounding or embedded whitespace. See \
             docs/guide/operator-alerts.md",
        );
    }
    if pd_key.is_empty() && !pd_url.is_empty() {
        return warn(
            "`[alerts] pagerduty_url` is set but no `pagerduty_routing_key` is configured, so no \
             PagerDuty events will be delivered"
                .to_owned(),
            "Set [alerts] pagerduty_routing_key (or AUTUMN_ALERTS__PAGERDUTY_ROUTING_KEY), or \
             remove pagerduty_url. See docs/guide/operator-alerts.md",
        );
    }
    if !pd_key.is_empty() && !pd_url.is_empty() && !is_absolute_http_url_doctor(pd_url) {
        return warn(
            format!(
                "`[alerts] pagerduty_url` (\"{pd_url}\") is not an absolute http(s) URL, so the \
                 SSRF-hardened HTTP client cannot dispatch it and no PagerDuty events will be \
                 delivered"
            ),
            "Set [alerts] pagerduty_url (or AUTUMN_ALERTS__PAGERDUTY_URL) to an absolute URL like \
             https://events.pagerduty.com/v2/enqueue, or remove it to use the default. See \
             docs/guide/operator-alerts.md",
        );
    }
    if !slack.is_empty() && !is_absolute_https_url_doctor(slack) {
        return warn(
            format!(
                "`[alerts] slack_webhook_url` (\"{slack}\") is not an absolute https URL, so no \
                 Slack alerts will be delivered; Slack only exposes https incoming-webhook \
                 endpoints and the HTTP client cannot dispatch a relative value"
            ),
            "Set [alerts] slack_webhook_url (or AUTUMN_ALERTS__SLACK_WEBHOOK_URL) to your Slack \
             incoming-webhook URL (https://hooks.slack.com/services/…). See \
             docs/guide/operator-alerts.md",
        );
    }
    if !discord.is_empty() && !is_absolute_https_url_doctor(discord) {
        return warn(
            format!(
                "`[alerts] discord_webhook_url` (\"{discord}\") is not an absolute https URL, so no \
                 Discord alerts will be delivered; use the Slack-compatible endpoint \
                 (https://discord.com/api/webhooks/…/slack)"
            ),
            "Set [alerts] discord_webhook_url (or AUTUMN_ALERTS__DISCORD_WEBHOOK_URL) to your \
             Discord webhook's Slack-compatible URL (append /slack). See \
             docs/guide/operator-alerts.md",
        );
    }

    pass(if configured {
        "configured native alert transports (PagerDuty/Slack/Discord) look deliverable"
    } else {
        "no native alert transports configured"
    })
}

/// Check that a configured `[alerts] error_rate_threshold` is a usable 5xx rate
/// (issue #1610).
///
/// The runtime compares the threshold against a rate computed as
/// `err_delta / req_delta` (`crates/autumn-web/src/alerts.rs`'s `evaluate_error_rate`), i.e.
/// a **fraction in `[0, 1]`**, so the only meaningful thresholds are in `(0, 1]`.
/// A non-finite value (`nan`/`inf`) or one `> 1` makes `rate >= threshold` false
/// for every possible rate — the 5xx alert would NEVER fire; a value `<= 0` makes
/// it fire on a 0%-error window. The runtime (`AlerterSettings::from_config`)
/// sanitizes such a value by falling back to the default, but doctor still flags
/// it so the operator fixes the config rather than silently running on the default.
///
/// `raw` is the RAW resolved value (empty when unset — the default `0.05` is used,
/// which is valid). In **production** an invalid value warns with a dedicated
/// message naming it; outside production it passes quietly (alerts are optional
/// locally), matching the leniency of the other alert checks. Never blocks beyond
/// a warning.
///
/// The returned check name is `"alert_error_rate_threshold"`.
pub fn check_alert_error_rate_threshold_impl(raw: &str, is_production: bool) -> CheckResult {
    const NAME: &str = "alert_error_rate_threshold";
    let trimmed = raw.trim();
    // Unset or cleared: the runtime uses the default 0.05.
    if trimmed.is_empty() {
        return CheckResult {
            name: NAME,
            status: CheckStatus::Pass,
            detail: Some("no [alerts] error_rate_threshold set (defaults to 0.05)".into()),
            hint: None,
        };
    }
    // A finite fraction in (0, 1]. `parse::<f64>` accepts `nan`/`inf`, which `is_finite` rejects.
    let valid = trimmed
        .parse::<f64>()
        .is_ok_and(|v| v.is_finite() && v > 0.0 && v <= 1.0);
    if valid {
        return CheckResult {
            name: NAME,
            status: CheckStatus::Pass,
            detail: Some(format!(
                "[alerts] error_rate_threshold ({trimmed}) is a valid 5xx rate in (0, 1]"
            )),
            hint: None,
        };
    }
    if is_production {
        CheckResult {
            name: NAME,
            status: CheckStatus::Warn,
            detail: Some(format!(
                "[alerts] error_rate_threshold (\"{trimmed}\") is not a valid rate in (0, 1]; \
                 the 5xx alert will not work as intended (the runtime falls back to the default \
                 0.05)"
            )),
            hint: Some(
                "Set [alerts] error_rate_threshold (or AUTUMN_ALERTS__ERROR_RATE_THRESHOLD) to a \
                 fraction in (0, 1], e.g. 0.05 for 5%. See docs/guide/operator-alerts.md",
            ),
        }
    } else {
        CheckResult {
            name: NAME,
            status: CheckStatus::Pass,
            detail: Some(format!(
                "[alerts] error_rate_threshold (\"{trimmed}\") is not a valid rate in (0, 1] \
                 (optional outside production; the runtime falls back to the default 0.05)"
            )),
            hint: None,
        }
    }
}

/// Check a single `[auth.oauth2.<provider>]` entry for common misconfigurations.
///
/// - In production (`is_production = true`): fails when `client_secret` is empty.
/// - Outside production: warns when `client_secret` is empty.
///
/// The returned check name is `"oauth2_provider"`.
pub fn check_oauth2_provider_impl(
    provider_name: &str,
    client_id: &str,
    client_secret: &str,
    is_production: bool,
) -> CheckResult {
    // `name` is `&'static str`, so the provider name goes in `detail`.
    let detail_prefix = format!("[auth.oauth2.{provider_name}]");

    if client_id.trim().is_empty() {
        return if is_production {
            CheckResult {
                name: "oauth2_provider",
                status: CheckStatus::Fail,
                detail: Some(format!(
                    "{detail_prefix}: client_id is empty — OAuth2 login will fail in production"
                )),
                hint: Some(
                    "Set client_id via AUTUMN_AUTH__OAUTH2__<PROVIDER>__CLIENT_ID \
                     or in autumn.toml",
                ),
            }
        } else {
            CheckResult {
                name: "oauth2_provider",
                status: CheckStatus::Warn,
                detail: Some(format!(
                    "{detail_prefix}: client_id is empty (OK for dev if using env vars)"
                )),
                hint: Some("Set client_id before deploying to production"),
            }
        };
    }

    if client_secret.trim().is_empty() {
        return if is_production {
            CheckResult {
                name: "oauth2_provider",
                status: CheckStatus::Fail,
                detail: Some(format!(
                    "{detail_prefix}: client_secret is empty — OAuth2 login will fail in production"
                )),
                hint: Some(
                    "Set client_secret via AUTUMN_AUTH__OAUTH2__<PROVIDER>__CLIENT_SECRET \
                     or autumn credentials edit",
                ),
            }
        } else {
            CheckResult {
                name: "oauth2_provider",
                status: CheckStatus::Warn,
                detail: Some(format!(
                    "{detail_prefix}: client_secret is empty (OK for dev if using env vars)"
                )),
                hint: Some("Set client_secret before deploying to production"),
            }
        };
    }

    CheckResult {
        name: "oauth2_provider",
        status: CheckStatus::Pass,
        detail: Some(format!("{detail_prefix}: provider is correctly configured")),
        hint: None,
    }
}

/// Check that List-Unsubscribe is wired when any `#[mailer]` declares
/// `list_unsubscribe` (pure, injectable for tests).
///
/// - No `list_unsubscribe` usage, or the transport is disabled (no mail is
///   emitted) → pass.
/// - Usage with a base URL or mailto configured → pass.
/// - Usage with neither configured → **fail** in production (Gmail/Yahoo will
///   reject the bulk mail) and **warn** outside production so
///   `autumn doctor --strict` still surfaces it before deploy.
pub fn check_mail_unsubscribe_config_impl(
    has_list_unsubscribe_usage: bool,
    base_url: Option<&str>,
    mailto: Option<&str>,
    transport_disabled: bool,
    is_production: bool,
    token_ttl_days: i64,
) -> CheckResult {
    let base_url = base_url.map(str::trim).filter(|s| !s.is_empty());
    let mailto = mailto.map(str::trim).filter(|s| !s.is_empty());
    let any_set = base_url.is_some() || mailto.is_some();

    // `MailConfig::validate` runs these checks at boot whatever the usage or transport, so they
    // come before the early returns below.
    if token_ttl_days <= 0 {
        return CheckResult {
            name: "mail_unsubscribe",
            status: CheckStatus::Fail,
            detail: Some(format!(
                "mail.unsubscribe_token_ttl_days must be a positive number of days (got {token_ttl_days})"
            )),
            hint: Some(
                "Set mail.unsubscribe_token_ttl_days to a positive value (default 30); a non-positive value would make every unsubscribe token immediately expired",
            ),
        };
    }

    // Production rejects a malformed base_url or mailto: mailbox providers require HTTPS one-click
    // or a real mailbox.
    if is_production {
        if let Some(url) = base_url
            && !is_valid_https_base_url_doctor(url)
        {
            return CheckResult {
                name: "mail_unsubscribe",
                status: CheckStatus::Fail,
                detail: Some(format!(
                    "mail.unsubscribe_base_url is set to an invalid value ({url:?}): \
                     the runtime requires an absolute https:// URL with a real host"
                )),
                hint: Some(
                    "Use an absolute https:// URL with a host and no query/fragment, e.g. https://app.example.com",
                ),
            };
        }
        if let Some(addr) = mailto
            && !is_valid_mailto_address_doctor(addr)
        {
            return CheckResult {
                name: "mail_unsubscribe",
                status: CheckStatus::Fail,
                detail: Some(format!(
                    "mail.unsubscribe_mailto is set to an invalid value ({addr:?}): \
                     the runtime requires a bare mailbox address or mailto: URI"
                )),
                hint: Some(
                    "Use a mailbox like unsubscribe@example.com (or mailto:unsubscribe@example.com)",
                ),
            };
        }
    }

    if !has_list_unsubscribe_usage {
        return CheckResult {
            name: "mail_unsubscribe",
            status: CheckStatus::Pass,
            detail: Some("no #[mailer] declares list_unsubscribe".into()),
            hint: None,
        };
    }
    if transport_disabled {
        return CheckResult {
            name: "mail_unsubscribe",
            status: CheckStatus::Pass,
            detail: Some("mail.transport is disabled; no list mail is emitted".into()),
            hint: None,
        };
    }

    if any_set {
        return mail_unsubscribe_configured_result(base_url.is_some(), is_production);
    }
    let detail = Some(
        "a #[mailer] declares list_unsubscribe but neither mail.unsubscribe_base_url \
         nor mail.unsubscribe_mailto is configured"
            .into(),
    );
    let hint = Some(
        "Set mail.unsubscribe_base_url (e.g. https://app.example.com) or mail.unsubscribe_mailto so RFC 8058 List-Unsubscribe headers can be emitted",
    );
    if is_production {
        CheckResult {
            name: "mail_unsubscribe",
            status: CheckStatus::Fail,
            detail,
            hint,
        }
    } else {
        CheckResult {
            name: "mail_unsubscribe",
            status: CheckStatus::Warn,
            detail,
            hint,
        }
    }
}

/// Result for a configured unsubscribe destination (a valid `base_url` and/or
/// `mailto` is set, a list mailer is in use, and the transport is active).
///
/// A `base_url` drives the framework's one-click HTTP endpoint, which must
/// persist opt-outs. The runtime fails closed in production when a base URL is
/// set but no suppression backend (a database pool, or a `SuppressionStore`
/// registered via `AppBuilder::with_suppression_store`) is available. doctor
/// can't see a programmatically registered store, so it warns rather than
/// greenlight a config the app may reject at startup — under `--strict` this
/// surfaces as an error. A mailto-only destination needs no store, so it passes.
pub(super) fn mail_unsubscribe_configured_result(
    base_url_set: bool,
    is_production: bool,
) -> CheckResult {
    if is_production && base_url_set {
        return CheckResult {
            name: "mail_unsubscribe",
            status: CheckStatus::Warn,
            detail: Some(
                "mail.unsubscribe_base_url is set, so the one-click endpoint must persist \
                 opt-outs; the runtime fails closed in production unless a suppression backend \
                 (a database pool, or a SuppressionStore registered via \
                 AppBuilder::with_suppression_store) is available — which doctor cannot verify \
                 statically"
                    .into(),
            ),
            hint: Some(
                "Configure a database pool (db feature) or register a SuppressionStore before deploying so one-click unsubscribes are recorded",
            ),
        };
    }
    CheckResult {
        name: "mail_unsubscribe",
        status: CheckStatus::Pass,
        detail: Some("list_unsubscribe is wired (unsubscribe URL/mailto configured)".into()),
        hint: None,
    }
}

/// Mirror of `autumn_web`'s `is_valid_https_base_url` (mail module, feature-gated
/// so not reachable from the CLI build). Kept byte-for-byte in sync so
/// `autumn doctor --strict` rejects exactly what the runtime rejects at boot.
pub(super) fn is_valid_https_base_url_doctor(url: &str) -> bool {
    if url
        .chars()
        .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '<' | '>'))
    {
        return false;
    }
    match url.strip_prefix("https://") {
        Some(rest) if !rest.is_empty() && !rest.starts_with('/') => {}
        _ => return false,
    }
    let Ok(parsed) = ::url::Url::parse(url) else {
        return false;
    };
    parsed.scheme() == "https"
        && parsed.host_str().is_some_and(|h| !h.is_empty())
        && parsed.username().is_empty()
        && parsed.password().is_none()
        && parsed.query().is_none()
        && parsed.fragment().is_none()
}

/// Whether `url` is an absolute http(s) URL that the runtime's HTTP client would
/// actually dispatch — the exact absoluteness rule an `[alerts] webhook_url`
/// must satisfy to deliver.
///
/// `autumn_web`'s `http_client::Client::build_request` sends a URL verbatim ONLY
/// when it starts with `http://` or `https://`; any other string is treated as a
/// path to be joined onto a base-url alias, and an alert webhook (posted via
/// `named(&url).post(&url)`) has no such alias, so a relative value like
/// `hooks.example/x` fails EVERY signed send. Mirror that rule byte-for-byte:
/// accept BOTH schemes (the runtime does not require TLS, so neither do we) and
/// additionally require the URL to parse with a non-empty host — a value such as
/// `https://` or `http:///path` carries the prefix yet reqwest cannot send it.
///
/// Deliberately MORE permissive than [`is_valid_https_base_url_doctor`]
/// (https-only; forbids query/fragment/userinfo): a webhook URL is a full
/// endpoint the runtime posts as-is, so rejecting `http://` or a query string
/// here would warn about configs that deliver fine — a false positive.
pub(super) fn is_absolute_http_url_doctor(url: &str) -> bool {
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return false;
    }
    ::url::Url::parse(url)
        .ok()
        .and_then(|parsed| parsed.host_str().map(|h| !h.is_empty()))
        .unwrap_or(false)
}

/// Mirror of `autumn_web`'s `is_valid_mailto_address` (see above).
pub(super) fn is_valid_mailto_address_doctor(value: &str) -> bool {
    // Reject control characters and RFC 2369 delimiters (`<`, `>`, `,`) anywhere in the value.
    if value
        .chars()
        .any(|c| c.is_control() || matches!(c, '<' | '>' | ','))
    {
        return false;
    }
    let address = value
        .trim()
        .strip_prefix("mailto:")
        .unwrap_or_else(|| value.trim());
    let address = address.split('?').next().unwrap_or("");
    match address.split_once('@') {
        Some((local, domain)) => {
            !local.is_empty()
                && !domain.is_empty()
                && domain.contains('.')
                && !address.contains(char::is_whitespace)
                && !address.contains([':', '/'])
        }
        None => false,
    }
}

/// Whether `value` parses as the SAME lettre `Mailbox` (`lettre::message::Mailbox`)
/// the alert mail send path requires of every recipient — EXACT parity with the
/// runtime's `is_valid_alert_mailbox` (`crates/autumn-web/src/alerts.rs`), which validates
/// `[alerts] email` with `email.parse::<lettre::message::Mailbox>()`.
///
/// The runtime hands `[alerts] email` verbatim to `Mail::builder().to(...)`, and
/// lettre parses the recipient only at SEND time (`parse_mailbox`/`lettre_message`),
/// not when the alert `Mail` is built. Reusing the exact same parser here means
/// doctor accepts precisely what the runtime accepts — bare mailboxes
/// (`ops@example.com`), `+`-addressing (`a+b@sub.example.co`) AND RFC 5322
/// display-name forms (`Ops <ops@example.com>`) — instead of a hand-rolled
/// approximation that was STRICTER than lettre and rejected valid display-name
/// mailboxes, producing a false `autumn doctor --strict` failure on a config the
/// runtime registers and delivers to fine.
///
/// A `mailto:` URI (e.g. `mailto:oncall@example.com`) is still rejected: lettre's
/// parser treats the whole string as one mailbox and the `:` is not valid in a
/// dot-atom local part, so it fails to parse — matching the runtime, where such a
/// value fails EVERY delivery with `MailError::InvalidAddress`.
///
/// lettre is reachable from the CLI via `autumn_web`'s `mail`-gated re-export
/// (`autumn_web::reexports::lettre`); the default (Postgres) CLI enables that
/// feature via the `postgres` bundle, so no direct `lettre` dependency is
/// required.
#[cfg(feature = "postgres")]
pub(super) fn is_valid_alert_mailbox_doctor(value: &str) -> bool {
    value
        .parse::<autumn_web::reexports::lettre::message::Mailbox>()
        .is_ok()
}

/// `SQLite` backend-flip build fallback: the `mail` feature (and its `lettre`
/// re-export) is not compiled under `--features sqlite`, so this syntactic check
/// stands in for the lettre `Mailbox` parser. The alert-email doctor check is a
/// Postgres-runtime concern; the fallback keeps the sqlite CLI compiling without
/// pulling the pg-only `mail` path while agreeing with lettre for the cases
/// doctor validates: it accepts a bare `local@domain` mailbox and the RFC 5322
/// display-name form `Name <local@domain>` (validating the bracketed address),
/// and rejects scheme-prefixed / whitespaced / `@`-malformed / empty values. Full
/// lettre parity applies to the default (Postgres) build.
#[cfg(not(feature = "postgres"))]
pub(super) fn is_valid_alert_mailbox_doctor(value: &str) -> bool {
    let value = value.trim();
    // Accept `Name <local@domain>` by validating the bracketed address; the
    // display-name text before `<` is free-form and not checked.
    let addr = match (value.rfind('<'), value.rfind('>')) {
        (Some(lt), Some(gt)) if gt > lt => value[lt + 1..gt].trim(),
        _ => value,
    };
    if addr.is_empty() || addr.contains(':') || addr.contains(char::is_whitespace) {
        return false;
    }
    let mut parts = addr.split('@');
    match (parts.next(), parts.next(), parts.next()) {
        (Some(local), Some(domain), None) => {
            !local.is_empty() && !domain.is_empty() && domain.contains('.')
        }
        _ => false,
    }
}
