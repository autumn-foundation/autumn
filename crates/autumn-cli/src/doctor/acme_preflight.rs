//! ACME port, DNS, DNS-01 and tenancy preflight checks.

#[cfg(feature = "tls")]
use super::acme_checks::AcmeDoctorConfig;
use super::types::{CheckResult, CheckStatus};

// ── ACME preflight checks (issue #1608) ──────────────────────────────────────
//
// These run only under `autumn doctor --online`, so offline `doctor` stays fast and non-flaky.
// Each grader is a pure function of injected inputs with a thin, bounded I/O wrapper.

/// Reachability of a TCP port, as observed by a bounded connect attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortReachability {
    /// The connection succeeded.
    Open,
    /// The connection was actively refused (nothing listening).
    Refused,
    /// The attempt timed out (filtered/unroutable).
    TimedOut,
    /// Another error prevented the attempt (DNS failure, unroutable, …).
    Error,
}

/// Grade whether the ACME challenge port (80) and HTTPS port (443) are
/// reachable on the configured domain (pure; injectable for tests).
///
/// HTTP-01 validation requires the CA to reach `:80`, so a refused/timed-out
/// `:80` is a **Fail**. `:443` merely being down yet is a **Warn** (the listener
/// may not be up during preflight).
///
/// Under DNS-01 the CA never connects to `:80` — domain control is proved by a
/// TXT record — so an unreachable `:80` costs only the HTTP→HTTPS redirect for
/// visitors who type `http://`. Grading it a **Fail** would make `doctor
/// --online --strict` reject a perfectly correct wildcard deployment on a host
/// that deliberately exposes only `:443`.
#[must_use]
pub fn check_acme_ports_for_challenge(
    domain: &str,
    port_80: PortReachability,
    port_443: PortReachability,
    dns01: bool,
) -> CheckResult {
    match port_80 {
        PortReachability::Refused | PortReachability::TimedOut | PortReachability::Error => {
            return if dns01 {
                CheckResult {
                    name: "acme_ports",
                    status: CheckStatus::Warn,
                    detail: Some(format!(
                        "port 80 on {domain} is not reachable ({port_80:?}); DNS-01 issuance does \
                         not need it, but visitors who type http:// will not be redirected to \
                         HTTPS"
                    )),
                    hint: Some(
                        "Optional under DNS-01: open inbound TCP/80 only if you want the \
                         HTTP→HTTPS redirect",
                    ),
                }
            } else {
                CheckResult {
                    name: "acme_ports",
                    status: CheckStatus::Fail,
                    detail: Some(format!(
                        "port 80 on {domain} is not reachable ({port_80:?}); the ACME CA validates \
                         HTTP-01 over port 80"
                    )),
                    hint: Some(
                        "Open inbound TCP/80 to this host (or forward it) so Let's Encrypt can \
                         reach the HTTP-01 challenge",
                    ),
                }
            };
        }
        PortReachability::Open => {}
    }
    match port_443 {
        PortReachability::Open => CheckResult {
            name: "acme_ports",
            status: CheckStatus::Pass,
            detail: Some(format!("ports 80 and 443 on {domain} are reachable")),
            hint: None,
        },
        other => CheckResult {
            name: "acme_ports",
            status: CheckStatus::Warn,
            detail: Some(format!(
                "port 80 on {domain} is reachable but port 443 is not yet ({other:?})"
            )),
            hint: Some("Ensure the HTTPS listener is up and inbound TCP/443 is open"),
        },
    }
}

/// The DNS resolution outcome for a domain, relative to this host's public IPs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DnsPointsHere {
    /// Every resolved address is one of this host's local public IPs.
    Matches,
    /// Some resolved addresses point here, but at least one does NOT. HTTP-01's
    /// challenge-token map is per-process, so if the CA validates against a
    /// resolved address that is not this host it 404s and issuance fails — a
    /// partial match is therefore not a clean pass. Graded a Warn (not a hard
    /// Fail) because `local_ips()` is best-effort and usually discovers only the
    /// single outbound source IP, so a legitimately multi-homed / multi-A host
    /// can land here; the unmatched addresses are named so the operator can act.
    PartialMatch {
        /// The resolved addresses that are NOT known local public IPs.
        unmatched: Vec<String>,
    },
    /// The domain resolves, but to none of this host's IPs.
    ResolvesElsewhere {
        /// The resolved addresses (for the message).
        resolved: Vec<String>,
    },
    /// The domain could not be resolved.
    Unresolved,
    /// This host's own public IPs could not be determined.
    LocalIpsUnknown,
}

/// Grade whether an ACME domain's DNS points at this host (pure; injectable).
///
/// Under HTTP-01 a clear mismatch is a **Fail** (the CA will hit the wrong
/// host); an indeterminate result (can't resolve, or can't tell where "here"
/// is) is a **Warn** rather than a hard failure, since split-horizon DNS and NAT
/// make "points here" unknowable from inside the host.
///
/// `dns01` softens all of that (issue #1620). "Does this domain resolve to THIS
/// host" is an HTTP-01 question: the CA
/// fetches the challenge token over `:80` from whatever the name resolves to, so
/// a mismatch means issuance hits the wrong server. Under DNS-01 the CA never
/// connects to this host at all — it reads a TXT record — so pointing the domain
/// at a load balancer, a CDN edge, or any other front end is not merely allowed,
/// it is the normal shape of the deployment this feature exists for. Grading it
/// a **Fail** would make `doctor --online --strict` reject a correct wildcard
/// deployment.
///
/// The check still runs, because where the name points is worth *reporting* —
/// it is just not a failure. Under DNS-01 every inconclusive-or-elsewhere
/// outcome is graded **Pass** with the addresses named.
#[must_use]
pub fn check_acme_dns_for_challenge(
    domain: &str,
    outcome: &DnsPointsHere,
    dns01: bool,
) -> CheckResult {
    if dns01 {
        return match outcome {
            DnsPointsHere::Unresolved => CheckResult {
                name: "acme_dns",
                status: CheckStatus::Warn,
                detail: Some(format!(
                    "{domain} did not resolve to any address; DNS-01 issuance does not need it \
                     to, but visitors will not reach the app until it does"
                )),
                hint: Some(
                    "Publish A/AAAA records for the domain (and a wildcard record for tenant \
                     subdomains) so traffic reaches this deployment",
                ),
            },
            DnsPointsHere::Matches => CheckResult {
                name: "acme_dns",
                status: CheckStatus::Pass,
                detail: Some(format!("{domain} resolves to this host")),
                hint: None,
            },
            _ => CheckResult {
                name: "acme_dns",
                status: CheckStatus::Pass,
                detail: Some(format!(
                    "{domain} resolves somewhere other than this host, which DNS-01 does not \
                     care about: the CA reads a TXT record rather than connecting here"
                )),
                hint: None,
            },
        };
    }
    match outcome {
        DnsPointsHere::Matches => CheckResult {
            name: "acme_dns",
            status: CheckStatus::Pass,
            detail: Some(format!("{domain} resolves to this host")),
            hint: None,
        },
        DnsPointsHere::PartialMatch { unmatched } => CheckResult {
            name: "acme_dns",
            status: CheckStatus::Warn,
            detail: Some(format!(
                "{domain} resolves to this host but also to {} which {} not one of this host's \
                 addresses; HTTP-01's challenge token is served only by this process, so the ACME \
                 CA validating against an unmatched address would 404",
                unmatched.join(", "),
                if unmatched.len() == 1 { "is" } else { "are" }
            )),
            hint: Some(
                "Point every A/AAAA record for the domain at this host (or remove the extra \
                 addresses); a stray record can send the CA's HTTP-01 probe to a different server",
            ),
        },
        DnsPointsHere::ResolvesElsewhere { resolved } => CheckResult {
            name: "acme_dns",
            status: CheckStatus::Fail,
            detail: Some(format!(
                "{domain} resolves to {} which is not one of this host's addresses; HTTP-01 \
                 validation will reach a different server",
                resolved.join(", ")
            )),
            hint: Some(
                "Point the domain's A/AAAA records at this host, or run ACME on the host the \
                 domain resolves to",
            ),
        },
        DnsPointsHere::Unresolved => CheckResult {
            name: "acme_dns",
            status: CheckStatus::Warn,
            detail: Some(format!("{domain} did not resolve to any address")),
            hint: Some("Publish A/AAAA records for the domain before requesting a certificate"),
        },
        DnsPointsHere::LocalIpsUnknown => CheckResult {
            name: "acme_dns",
            status: CheckStatus::Warn,
            detail: Some(format!(
                "could not determine this host's public IPs, so cannot confirm {domain} points \
                 here"
            )),
            hint: None,
        },
    }
}

// ── DNS-01 / wildcard preflight checks (issue #1620) ─────────────────────────
//
// The three failures DNS-01 adds over HTTP-01: a credential the app cannot read, a zone whose
// `_acme-challenge` name public DNS cannot answer for, and a certificate that does not cover the
// tenant subdomains `tenancy.base_domain` serves. Each grader is a pure function of its inputs.

/// What the DNS provider credential lookup found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DnsCredentialOutcome {
    /// No `[server.tls.acme.dns]` section — HTTP-01 issuance, nothing to grade.
    NotConfigured,
    /// The section is present but does not deserialize (an unknown provider, or
    /// an inline secret the runtime refuses). Carries the rendered error.
    Malformed(String),
    /// The credential carries everything the provider needs.
    Usable {
        /// The provider name, for the message.
        provider: String,
        /// The credentials-store key it was read from.
        key: String,
    },
    /// The credential is missing or incomplete. Carries the runtime's own
    /// message, which names the missing field and where to put it.
    Unusable(String),
}

/// Grade the DNS-01 provider credential (pure; injectable).
///
/// A **Fail**: without a usable credential the app cannot write a single
/// challenge record, so every issuance and every renewal fails — and, unlike a
/// wrong hostname, nothing about the running app reveals it until the
/// certificate is already expiring.
#[must_use]
pub fn check_acme_dns_credential_impl(outcome: &DnsCredentialOutcome) -> CheckResult {
    match outcome {
        DnsCredentialOutcome::NotConfigured => CheckResult {
            name: "acme_dns_credential",
            status: CheckStatus::Pass,
            detail: Some(
                "no [server.tls.acme.dns] section: issuance uses HTTP-01, which needs no DNS \
                 provider credential"
                    .to_owned(),
            ),
            hint: None,
        },
        DnsCredentialOutcome::Malformed(error) => CheckResult {
            name: "acme_dns_credential",
            status: CheckStatus::Fail,
            detail: Some(format!("[server.tls.acme.dns] does not load: {error}")),
            hint: Some(
                "Fix the section: `provider` must be one of cloudflare/route53/exec, and API \
                 tokens belong in the encrypted credentials store (`autumn credentials edit`) or \
                 an AUTUMN_ACME_DNS_* environment variable — never in autumn.toml",
            ),
        },
        DnsCredentialOutcome::Usable { provider, key } => CheckResult {
            name: "acme_dns_credential",
            status: CheckStatus::Pass,
            detail: Some(format!(
                "the {provider} DNS-01 credential `{key}` carries the fields it needs"
            )),
            hint: None,
        },
        DnsCredentialOutcome::Unusable(message) => CheckResult {
            name: "acme_dns_credential",
            status: CheckStatus::Fail,
            detail: Some(message.clone()),
            hint: Some(
                "Without it no _acme-challenge record can be written, so every issuance and \
                 renewal fails. Run `autumn credentials edit` to add the credential",
            ),
        },
    }
}

/// Read the DNS provider credential the way the runtime does and grade it.
///
/// Reads the encrypted credentials store for `profile`, overlaid with the
/// documented `AUTUMN_ACME_DNS_*` environment variables — the same resolution
/// order `build_dns_challenge` uses at boot, so a Pass here means the app will
/// find the same credential.
#[cfg(feature = "tls")]
#[must_use]
pub fn resolve_acme_dns_credential(
    config: &AcmeDoctorConfig,
    profile: &str,
    base_dir: &std::path::Path,
) -> DnsCredentialOutcome {
    use autumn_web::acme::dns::{DnsCredential, process_env, validate_credential};

    if let Some(error) = &config.dns_error {
        return DnsCredentialOutcome::Malformed(error.clone());
    }
    let Some(dns) = config.dns.as_ref() else {
        return DnsCredentialOutcome::NotConfigured;
    };
    let store = autumn_web::credentials::load_credentials(profile, base_dir).unwrap_or_default();
    let credential = DnsCredential::resolve(dns, &store, &process_env);
    let key = dns.credential.trim().to_owned();
    match validate_credential(dns.provider, &key, &credential) {
        Ok(()) => DnsCredentialOutcome::Usable {
            provider: dns.provider.as_str().to_owned(),
            key,
        },
        Err(message) => DnsCredentialOutcome::Unusable(message),
    }
}

/// What public DNS said about a zone's `_acme-challenge` name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChallengeDnsVisibility {
    /// Public DNS answers authoritatively for the name (whether or not a record
    /// is currently published there).
    Answered {
        /// How many TXT values are currently visible — normally `0` between
        /// issuances.
        values: usize,
    },
    /// A record is still published from an earlier run.
    Stale {
        /// How many leftover TXT values are visible.
        values: usize,
    },
    /// The resolver could not answer for the name.
    Unanswerable(String),
}

/// Grade whether a DNS-01 challenge TXT record would be visible in public DNS
/// (pure; injectable).
///
/// A name public DNS cannot answer for is a **Fail**: the CA queries public DNS,
/// so a broken or missing delegation means every DNS-01 validation fails no
/// matter how correctly the record is written. Leftover records are a **Warn** —
/// harmless for issuance, but the fingerprint of an earlier run that died before
/// cleanup.
#[must_use]
pub fn check_acme_dns_propagation_impl(
    fqdn: &str,
    visibility: &ChallengeDnsVisibility,
) -> CheckResult {
    match visibility {
        ChallengeDnsVisibility::Answered { .. } => CheckResult {
            name: "acme_dns_propagation",
            status: CheckStatus::Pass,
            detail: Some(format!(
                "public DNS answers for {fqdn}, so a published DNS-01 challenge record will be \
                 visible to the CA"
            )),
            hint: None,
        },
        ChallengeDnsVisibility::Stale { values } => CheckResult {
            name: "acme_dns_propagation",
            status: CheckStatus::Warn,
            detail: Some(format!(
                "{values} leftover TXT record(s) are still published at {fqdn}; an earlier \
                 issuance did not clean up"
            )),
            hint: Some(
                "Harmless for issuance, but worth removing: they are the fingerprint of an order \
                 that failed or was interrupted before cleanup",
            ),
        },
        ChallengeDnsVisibility::Unanswerable(reason) => CheckResult {
            name: "acme_dns_propagation",
            status: CheckStatus::Fail,
            detail: Some(format!(
                "public DNS could not answer for {fqdn}: {reason}. The ACME CA reads the DNS-01 \
                 challenge record from public DNS, so no wildcard certificate can be issued while \
                 this name is unanswerable"
            )),
            hint: Some(
                "Check that the zone's NS delegation is live and that its nameservers answer for \
                 the _acme-challenge name (a `dig TXT _acme-challenge.<domain>` from off-network \
                 should return NOERROR or NXDOMAIN, never SERVFAIL)",
            ),
        },
    }
}

/// Query the configured resolvers for a zone's `_acme-challenge` name.
///
/// Bounded and only run under `--online`, like the other active ACME probes. A
/// name that answers on ANY configured resolver is answerable; only a name no
/// resolver can answer for is graded a failure, so one flaky resolver does not
/// fail the check.
#[cfg(feature = "tls")]
#[must_use]
pub fn resolve_challenge_dns_visibility(
    fqdn: &str,
    resolvers: &[std::net::SocketAddr],
) -> ChallengeDnsVisibility {
    use autumn_web::acme::dns::resolver::lookup_txt_blocking;

    let mut last_error = "no resolvers were configured".to_owned();
    for resolver in resolvers {
        match lookup_txt_blocking(*resolver, fqdn, std::time::Duration::from_secs(3)) {
            Ok(answer) if answer.values.is_empty() => {
                return ChallengeDnsVisibility::Answered { values: 0 };
            }
            Ok(answer) => {
                return ChallengeDnsVisibility::Stale {
                    values: answer.values.len(),
                };
            }
            Err(e) => last_error = e,
        }
    }
    ChallengeDnsVisibility::Unanswerable(last_error)
}

/// Grade whether the configured certificate covers `tenancy.base_domain`
/// (pure; injectable).
///
/// A **Fail** when it does not: subdomain-per-tenant routing resolves a tenant
/// from the Host header, so every tenant subdomain would serve a certificate
/// name mismatch — the browser error that looks like the whole product is
/// broken. This is the check that catches `base_domain = "myapp.com"` with
/// `domains = ["myapp.com"]` and no wildcard.
#[must_use]
pub fn check_acme_tenancy_domain_impl(
    base_domain: Option<&str>,
    domains: &[String],
    covers_subdomains: bool,
) -> CheckResult {
    let Some(base) = base_domain.map(str::trim).filter(|b| !b.is_empty()) else {
        return CheckResult {
            name: "acme_tenancy_domain",
            status: CheckStatus::Pass,
            detail: Some(
                "no [tenancy] base_domain configured, so no tenant subdomains need certificate \
                 coverage"
                    .to_owned(),
            ),
            hint: None,
        };
    };
    if covers_subdomains {
        return CheckResult {
            name: "acme_tenancy_domain",
            status: CheckStatus::Pass,
            detail: Some(format!(
                "the configured certificate covers every subdomain of the [tenancy] base_domain \
                 {base}"
            )),
            hint: None,
        };
    }
    CheckResult {
        name: "acme_tenancy_domain",
        status: CheckStatus::Fail,
        detail: Some(format!(
            "[tenancy] base_domain is {base}, but [server.tls.acme] domains ({}) do not cover its \
             subdomains: every tenant host would serve a certificate name mismatch",
            domains.join(", ")
        )),
        hint: Some(
            "Add the wildcard `*.<base_domain>` to [server.tls.acme] domains and configure \
             [server.tls.acme.dns] — a wildcard can only be issued over DNS-01",
        ),
    }
}

/// Whether `domains` covers subdomains of `base_domain`, using the runtime's own
/// RFC 6125 matcher against a probe host no explicit SAN could plausibly name.
///
/// A certificate "covers tenant subdomains" only if an ARBITRARY one matches, so
/// the probe is a random-looking label: an explicit `tenant1.myapp.com` SAN must
/// not read as coverage for tenant 2.
#[must_use]
pub fn acme_covers_tenant_subdomains(base_domain: &str, domains: &[String]) -> bool {
    let base = base_domain.trim().trim_end_matches('.');
    if base.is_empty() {
        return false;
    }
    let probe = format!("autumn-doctor-probe-tenant.{base}");
    domains
        .iter()
        .any(|san| autumn_web::config::san_covers_host(san, &probe))
}

/// Thin bounded I/O wrapper: probe a TCP port on `domain` with a 2s connect
/// timeout, resolving the domain first.
#[must_use]
pub fn probe_port(domain: &str, port: u16) -> PortReachability {
    use std::net::ToSocketAddrs as _;
    let addrs = match (domain, port).to_socket_addrs() {
        Ok(addrs) => addrs.collect::<Vec<_>>(),
        Err(_) => return PortReachability::Error,
    };
    let Some(addr) = addrs.into_iter().next() else {
        return PortReachability::Error;
    };
    match std::net::TcpStream::connect_timeout(&addr, std::time::Duration::from_secs(2)) {
        Ok(_) => PortReachability::Open,
        Err(e) => match e.kind() {
            std::io::ErrorKind::ConnectionRefused => PortReachability::Refused,
            std::io::ErrorKind::TimedOut => PortReachability::TimedOut,
            _ => PortReachability::Error,
        },
    }
}
