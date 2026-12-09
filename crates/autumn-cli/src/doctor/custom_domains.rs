//! Custom domain checks and the public address probes.

use super::acme_preflight::{DnsPointsHere, PortReachability};
use super::types::{CheckResult, CheckStatus};

/// What `autumn doctor` found about one registered tenant custom domain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomDomainProbe {
    /// The registered hostname.
    pub hostname: String,
    /// The tenant it routes to.
    pub tenant: String,
    /// Its lifecycle state, as the registry recorded it.
    pub status: String,
    /// Where DNS says it points, judged against the CONFIGURED ingress.
    pub dns: CustomDomainDns,
}

/// Where a registered custom domain points, relative to the configured ingress.
///
/// Deliberately not [`DnsPointsHere`]: that grades against the addresses THIS
/// process can discover for itself, which is the right question for the
/// deployment's own certificate and the wrong one here. `autumn doctor` usually
/// runs from an operator's laptop or a deploy runner, and the ingress a tenant
/// is told to point at is a load balancer or an elastic IP — so a correctly
/// connected domain would grade as "resolves elsewhere" and fail the run.
/// Grading against `[server.tls.acme.custom_domains]`'s ingress asks what the
/// runtime verifier asks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CustomDomainDns {
    /// Every resolved address is a configured ingress address.
    PointsHere,
    /// The name resolves, but not to the ingress.
    PointsElsewhere {
        /// The addresses that are not the ingress.
        seen: Vec<String>,
    },
    /// The name does not resolve.
    Unresolved,
    /// The ingress itself could not be resolved to any address, so there is
    /// nothing to compare against — inconclusive, never a hard failure.
    IngressUnknown,
}

/// Grade the `[server.tls.acme.custom_domains]` section (offline, pure).
///
/// Returns `None` when the section is absent — custom domains are off and
/// there is nothing to say.
#[must_use]
pub fn check_custom_domains_config_impl(
    custom_domains: Option<&autumn_web::config::CustomDomainsConfig>,
    error: Option<&str>,
    registry: &CustomDomainRegistryRead,
) -> Option<CheckResult> {
    let registered = registry.domains.len();
    if let Some(error) = error {
        return Some(CheckResult {
            name: "custom_domains",
            status: CheckStatus::Fail,
            detail: Some(format!(
                "[server.tls.acme.custom_domains] does not load: {error}"
            )),
            hint: Some(
                "Fix the section (an unknown key is rejected outright) — the server will not \
                 boot with it as written",
            ),
        });
    }
    let cd = custom_domains?;
    if !cd.enabled {
        return Some(CheckResult {
            name: "custom_domains",
            status: CheckStatus::Pass,
            detail: Some(
                "[server.tls.acme.custom_domains] enabled = false: no tenant hostname is \
                 registrable"
                    .to_owned(),
            ),
            hint: None,
        });
    }
    if let Err(message) = cd.validate() {
        return Some(CheckResult {
            name: "custom_domains",
            status: CheckStatus::Fail,
            detail: Some(message),
            hint: Some("Fix [server.tls.acme.custom_domains]; the server exits at boot on this"),
        });
    }
    if let Some(unreadable) = registry.unreadable.as_ref() {
        return Some(CheckResult {
            name: "custom_domains",
            status: CheckStatus::Fail,
            detail: Some(format!(
                "the custom-domain registry cannot be read ({unreadable}); at boot this leaves \
                 every connected domain unrouted, and no new domain can be connected until it is \
                 fixed"
            )),
            hint: Some(
                "Check the ownership and mode of [server.tls.acme.custom_domains] store_dir — the \
                 server needs to read and write it",
            ),
        });
    }
    if !registry.skipped.is_empty() {
        return Some(CheckResult {
            name: "custom_domains",
            status: CheckStatus::Warn,
            detail: Some(format!(
                "{} of {} custom-domain records will not load ({}); the runtime serves the \
                 rest, those tenants' domains stop routing, and no new domain can be connected \
                 until they are fixed",
                registry.skipped.len(),
                registry.skipped.len() + registered,
                registry.skipped.join(", ")
            )),
            hint: Some(
                "Restore the affected records from a backup, or delete the files, then restart",
            ),
        });
    }
    if registered > cd.max_domains {
        return Some(CheckResult {
            name: "custom_domains",
            status: CheckStatus::Warn,
            detail: Some(format!(
                "{registered} domains are registered but max_domains is {}; the ones already \
                 stored still load and serve, but no new domain can be connected",
                cd.max_domains
            )),
            hint: Some("Raise [server.tls.acme.custom_domains] max_domains"),
        });
    }
    if let Some(warn) = check_custom_domain_instructions(cd, registry) {
        return Some(warn);
    }
    Some(CheckResult {
        name: "custom_domains",
        status: CheckStatus::Pass,
        detail: Some(format!(
            "custom domains are enabled; {registered} registered, cap {}",
            cd.max_domains
        )),
        hint: None,
    })
}

/// Warn when a registered domain gets no DNS instructions (#2643).
///
/// Uses [`RoutingRecord::for_hostname`](autumn_web::custom_domain::RoutingRecord::for_hostname),
/// as the tenant view does, so the two use one apex rule.
pub(super) fn check_custom_domain_instructions(
    cd: &autumn_web::config::CustomDomainsConfig,
    registry: &CustomDomainRegistryRead,
) -> Option<CheckResult> {
    use std::fmt::Write as _;
    const SHOWN: usize = 5;
    let ingress = cd.ingress();
    let unusable: Vec<(&str, String)> = registry
        .domains
        .iter()
        .filter_map(|(hostname, ..)| {
            autumn_web::custom_domain::RoutingRecord::for_hostname(hostname, &ingress)
                .err()
                .map(|e| (hostname.as_str(), e))
        })
        .collect();
    let (_, first) = unusable.first()?;
    let mut names = unusable
        .iter()
        .take(SHOWN)
        .map(|(hostname, _)| *hostname)
        .collect::<Vec<_>>()
        .join(", ");
    if unusable.len() > SHOWN {
        let _ = write!(names, " and {} more", unusable.len() - SHOWN);
    }
    let count = match unusable.len() {
        1 => "1 registered domain gets".to_owned(),
        n => format!("{n} registered domains get"),
    };
    Some(CheckResult {
        name: "custom_domains",
        status: CheckStatus::Warn,
        detail: Some(format!("{count} no DNS instructions ({names}): {first}")),
        hint: Some(
            "Set [server.tls.acme.custom_domains] ingress_ipv4 / ingress_ipv6 for apex \
             domains, and ingress_hostname for subdomains",
        ),
    })
}

/// Grade one registered custom domain's live DNS (pure; injectable).
///
/// A domain that reached `verified` or `active` and whose DNS has since moved
/// away is a **Fail**: it is serving a certificate for a hostname that no
/// longer reaches this deployment, and its next HTTP-01 renewal will fail. A
/// domain still `pending_dns` is expected not to point here yet, so it is
/// reported without failing the run.
#[must_use]
pub fn check_custom_domain_dns_impl(probe: &CustomDomainProbe) -> CheckResult {
    let CustomDomainProbe {
        hostname,
        tenant,
        status,
        dns,
    } = probe;
    let settled = status == "active" || status == "verified";
    match dns {
        CustomDomainDns::PointsHere => CheckResult {
            name: "custom_domain_dns",
            status: CheckStatus::Pass,
            detail: Some(format!(
                "{hostname} (tenant {tenant}) resolves to this deployment's ingress"
            )),
            hint: None,
        },
        CustomDomainDns::IngressUnknown => CheckResult {
            name: "custom_domain_dns",
            status: CheckStatus::Warn,
            detail: Some(format!(
                "cannot tell where {hostname} (tenant {tenant}) points: the configured ingress \
                 does not resolve to any address from here"
            )),
            hint: Some(
                "Check [server.tls.acme.custom_domains] ingress_hostname / ingress_ipv4 / \
                 ingress_ipv6",
            ),
        },
        CustomDomainDns::Unresolved if settled => CheckResult {
            name: "custom_domain_dns",
            status: CheckStatus::Fail,
            detail: Some(format!(
                "{hostname} (tenant {tenant}) is {status} but no longer resolves at all; it is \
                 serving a certificate nobody can reach, and its renewal will fail"
            )),
            hint: Some(
                "Ask the tenant to restore the record, or offboard the domain so renewals stop",
            ),
        },
        CustomDomainDns::Unresolved => CheckResult {
            name: "custom_domain_dns",
            status: CheckStatus::Warn,
            detail: Some(format!(
                "{hostname} (tenant {tenant}) is {status} and does not resolve yet"
            )),
            hint: Some("The tenant has not published the DNS record yet"),
        },
        CustomDomainDns::PointsElsewhere { seen } => CheckResult {
            name: "custom_domain_dns",
            status: if settled {
                CheckStatus::Fail
            } else {
                CheckStatus::Warn
            },
            detail: Some(format!(
                "{hostname} (tenant {tenant}) is {status} but resolves to {}, which {} not this \
                 deployment's ingress",
                seen.join(", "),
                if seen.len() == 1 { "is" } else { "are" }
            )),
            hint: Some(
                "Point the record back at this deployment's ingress, or offboard the domain",
            ),
        },
    }
}

/// What `autumn doctor` read at a pending domain's ownership TXT record
/// (#2642).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CustomDomainTxt {
    /// A resolver saw this registration's token.
    Present,
    /// Resolvers answered, and no TXT value is published.
    Missing,
    /// Resolvers answered with TXT values, none of them this registration's
    /// token.
    Stale {
        /// How many values were seen.
        values: usize,
    },
    /// No resolver answered.
    Unanswerable(String),
}

/// One pending domain's ownership record, for [`check_custom_domain_txt_impl`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomDomainOwnershipProbe {
    /// The registered hostname.
    pub hostname: String,
    /// The tenant it belongs to.
    pub tenant: String,
    /// The registration's token.
    pub token: String,
    /// What the TXT lookup found.
    pub txt: CustomDomainTxt,
}

/// Grade TXT answers from several resolvers against `token` (pure).
///
/// The runtime passes a domain when ANY server shows the token, so doctor
/// does the same: one stale cache must not read as a missing record.
#[must_use]
pub fn grade_custom_domain_txt(
    token: &str,
    answers: &[Result<Vec<String>, String>],
) -> CustomDomainTxt {
    let mut last_error = "no resolvers are configured".to_owned();
    let mut answered = false;
    let mut values = 0;
    for answer in answers {
        match answer {
            Ok(seen) if seen.iter().any(|v| v.trim() == token) => return CustomDomainTxt::Present,
            Ok(seen) => {
                answered = true;
                values = values.max(seen.len());
            }
            Err(e) => last_error.clone_from(e),
        }
    }
    match (answered, values) {
        (false, _) => CustomDomainTxt::Unanswerable(last_error),
        (true, 0) => CustomDomainTxt::Missing,
        (true, values) => CustomDomainTxt::Stale { values },
    }
}

/// Grade one pending domain's ownership TXT record (pure; injectable).
///
/// A separate check from `custom_domain_dns`, so an operator can tell "the
/// address record is wrong" from "the address is right, the TXT token is
/// missing or stale". Each is a Warn: a pending domain is expected to be
/// incomplete for a while.
#[must_use]
pub fn check_custom_domain_txt_impl(probe: &CustomDomainOwnershipProbe) -> CheckResult {
    let CustomDomainOwnershipProbe {
        hostname,
        tenant,
        token,
        txt,
    } = probe;
    let record = autumn_web::custom_domain::verification_record_name(hostname);
    let publish = "Publish the TXT record from the domain's DNS instructions; the address record \
                   alone does not verify a domain";
    match txt {
        CustomDomainTxt::Present => CheckResult {
            name: "custom_domain_txt",
            status: CheckStatus::Pass,
            detail: Some(format!(
                "{record} carries the ownership token for {hostname} (tenant {tenant})"
            )),
            hint: None,
        },
        CustomDomainTxt::Missing => CheckResult {
            name: "custom_domain_txt",
            status: CheckStatus::Warn,
            detail: Some(format!(
                "{hostname} (tenant {tenant}) is pending_dns: its ownership TXT record is not \
                 published. Expected `{record}` TXT `{token}`"
            )),
            hint: Some(publish),
        },
        CustomDomainTxt::Stale { values } => CheckResult {
            name: "custom_domain_txt",
            status: CheckStatus::Warn,
            detail: Some(format!(
                "{hostname} (tenant {tenant}) is pending_dns: {record} carries {values} value(s), \
                 none of them this registration's token `{token}`. A token from an earlier \
                 registration proves nothing for this one"
            )),
            hint: Some(publish),
        },
        CustomDomainTxt::Unanswerable(reason) => CheckResult {
            name: "custom_domain_txt",
            status: CheckStatus::Warn,
            detail: Some(format!(
                "cannot read {record} for {hostname} (tenant {tenant}): {reason}"
            )),
            hint: Some(
                "Check [server.tls.acme.custom_domains] resolvers and that outbound DNS (UDP/53) \
                 is allowed",
            ),
        },
    }
}

/// Read `hostname`'s ownership TXT record the way the runtime does, and grade
/// it against `token`.
///
/// Uses the runtime's lookup: the zone's authoritative servers too, not only
/// `resolvers`. A recursive resolver can cache a negative answer from before
/// the tenant published, and doctor must not warn about a record the runtime
/// already sees.
#[cfg(feature = "tls")]
#[must_use]
pub fn resolve_custom_domain_txt(
    hostname: &str,
    token: &str,
    resolvers: &[std::net::SocketAddr],
) -> CustomDomainTxt {
    use autumn_web::acme::dns::resolver::{UdpDnsLookup, txt_values};

    let record = autumn_web::custom_domain::verification_record_name(hostname);
    let lookup = UdpDnsLookup::new(std::time::Duration::from_secs(3));
    let answer = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime.block_on(txt_values(
            &record,
            resolvers,
            &lookup,
            std::time::Duration::from_secs(6),
        )),
        Err(e) => Err(format!("could not start a runtime for the TXT lookup: {e}")),
    };
    grade_custom_domain_txt(token, &[answer])
}

/// Grade port 80 on one ingress target, for tenant custom domains.
///
/// Deliberately independent of the deployment certificate's challenge mode.
/// Tenant certificates are ALWAYS validated over HTTP-01 — a tenant's zone is
/// the tenant's, so this deployment can hold no credential to write a DNS-01
/// `_acme-challenge` record in it — while the deployment's own certificate may
/// well use DNS-01, under which `check_acme_ports_for_challenge` calls a closed
/// port 80 optional. Without this check, an operator running DNS-01 with a
/// firewall that drops inbound TCP/80 sees a clean doctor run while every
/// tenant domain fails its order.
///
/// `probed` carries EVERY address the target resolves to, not just the first.
/// A load balancer published as several A/AAAA records is reached at whichever
/// one the CA's resolver hands back, so one unreachable member fails HTTP-01
/// for whatever share of tenants lands on it — a failure a single-address probe
/// reports as a clean pass.
#[must_use]
pub fn check_custom_domain_http01_impl(
    target: &str,
    probed: &[(String, PortReachability)],
) -> CheckResult {
    let unreachable: Vec<String> = probed
        .iter()
        .filter(|(_, state)| *state != PortReachability::Open)
        .map(|(addr, state)| format!("{addr} ({state:?})"))
        .collect();
    if probed.is_empty() {
        return CheckResult {
            name: "custom_domain_http01",
            status: CheckStatus::Fail,
            detail: Some(format!(
                "the custom-domain ingress ({target}) does not resolve to any address from here, \
                 so tenant HTTP-01 validation cannot be checked"
            )),
            hint: Some(
                "Check [server.tls.acme.custom_domains] ingress_hostname / ingress_ipv4 / \
                 ingress_ipv6",
            ),
        };
    }
    if unreachable.is_empty() {
        return CheckResult {
            name: "custom_domain_http01",
            status: CheckStatus::Pass,
            detail: Some(format!(
                "port 80 is reachable on all {} address(es) of the custom-domain ingress \
                 ({target})",
                probed.len()
            )),
            hint: None,
        };
    }
    CheckResult {
        name: "custom_domain_http01",
        status: CheckStatus::Fail,
        detail: Some(format!(
            "port 80 is not reachable on {} of the {} address(es) of the custom-domain ingress \
             ({target}): {}. Every tenant custom domain is validated over HTTP-01, whatever \
             challenge this deployment's own certificate uses",
            unreachable.len(),
            probed.len(),
            unreachable.join(", ")
        )),
        hint: Some(
            "Open inbound TCP/80 on every address behind the ingress tenants are told to point \
             at, so the CA can fetch /.well-known/acme-challenge for their hostnames",
        ),
    }
}

/// Probe `port` on EVERY address `target` resolves to, in resolution order.
///
/// An IP literal probes itself. A name that resolves to nothing returns an
/// empty list, which the caller reports rather than silently passing.
#[must_use]
pub fn probe_port_every_address(target: &str, port: u16) -> Vec<(String, PortReachability)> {
    let addrs = resolve_addresses(target);
    addrs
        .into_iter()
        .map(|addr| (addr.to_string(), probe_addr(addr, port)))
        .collect()
}

/// Probe one resolved address, skipping a second resolution of the name.
pub(super) fn probe_addr(addr: std::net::IpAddr, port: u16) -> PortReachability {
    let socket = std::net::SocketAddr::new(addr, port);
    match std::net::TcpStream::connect_timeout(&socket, std::time::Duration::from_secs(2)) {
        Ok(_) => PortReachability::Open,
        Err(e) => match e.kind() {
            std::io::ErrorKind::ConnectionRefused => PortReachability::Refused,
            std::io::ErrorKind::TimedOut => PortReachability::TimedOut,
            _ => PortReachability::Error,
        },
    }
}

/// Resolve `hostname` and grade it against the configured ingress, through the
/// SAME grader the runtime verifier uses — so doctor and the running app can
/// never disagree about whether a domain points here.
#[must_use]
pub fn resolve_custom_domain_dns(
    hostname: &str,
    ingress: &autumn_web::custom_domain::ExpectedIngress,
) -> CustomDomainDns {
    use autumn_web::custom_domain::{ObservedTarget, VerificationOutcome, grade_dns_verification};

    // Resolvers follow CNAMEs silently, so the ingress hostname's addresses are ADDED to the
    // configured ones: the union `CustomDomainTask::effective_ingress` builds at runtime.
    // Subdomains CNAME to a load balancer while apex domains use static A/AAAA records, so
    // both address sets must count.
    let mut expected = ingress.clone();
    if let Some(host) = expected.hostname.clone() {
        for addr in resolve_addresses(&host) {
            match addr {
                std::net::IpAddr::V4(v4) if !expected.ipv4.contains(&v4) => expected.ipv4.push(v4),
                std::net::IpAddr::V6(v6) if !expected.ipv6.contains(&v6) => expected.ipv6.push(v6),
                _ => {}
            }
        }
    }
    if expected.ipv4.is_empty() && expected.ipv6.is_empty() {
        return CustomDomainDns::IngressUnknown;
    }

    let observed = resolve_addresses(hostname);
    if observed.is_empty() {
        return CustomDomainDns::Unresolved;
    }
    // The verdict comes from the runtime grader. The addresses shown are recomputed rather than
    // parsed out of the grader's message, which is prose and may be reworded.
    let verdict = grade_dns_verification(&ObservedTarget::Addresses(observed.clone()), &expected);
    match verdict {
        // The address grader never returns `OwnershipUnproven`; the TXT token
        // is graded by `custom_domain_txt`.
        VerificationOutcome::PointsHere | VerificationOutcome::OwnershipUnproven { .. } => {
            CustomDomainDns::PointsHere
        }
        VerificationOutcome::Unresolved => CustomDomainDns::Unresolved,
        VerificationOutcome::PointsElsewhere { .. } => CustomDomainDns::PointsElsewhere {
            seen: observed
                .into_iter()
                .filter(|addr| !ingress_contains(&expected, *addr))
                .map(|addr| addr.to_string())
                .collect(),
        },
    }
}

/// Is `addr` one of the ingress addresses? Mirrors the runtime's own test, so
/// the addresses doctor names are exactly the ones the grader rejected.
pub(super) fn ingress_contains(
    expected: &autumn_web::custom_domain::ExpectedIngress,
    addr: std::net::IpAddr,
) -> bool {
    match addr {
        std::net::IpAddr::V4(v4) => expected.ipv4.contains(&v4),
        std::net::IpAddr::V6(v6) => expected.ipv6.contains(&v6),
    }
}

/// Every address `host` resolves to, or an empty list.
pub(super) fn resolve_addresses(host: &str) -> Vec<std::net::IpAddr> {
    use std::net::ToSocketAddrs as _;
    (host, 0_u16)
        .to_socket_addrs()
        .map(|addrs| addrs.map(|s| s.ip()).collect())
        .unwrap_or_default()
}

/// Read the custom-domain registry off disk, where the runtime store writes it.
///
/// Returns `(hostname, tenant, status, token)` per record, sorted. A file that will
/// not parse is skipped — the same treatment the runtime store gives it — so
/// one corrupt record does not blind the check to the rest.
#[must_use]
pub fn read_custom_domain_registry(store_dir: &std::path::Path) -> CustomDomainRegistryRead {
    let entries = match std::fs::read_dir(store_dir) {
        Ok(entries) => entries,
        // A missing directory means nothing is registered. An unreadable one is the fault the
        // runtime hits at boot, so it must not read as "no domains".
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return CustomDomainRegistryRead::default();
        }
        Err(e) => {
            return CustomDomainRegistryRead {
                unreadable: Some(format!("{}: {e}", store_dir.display())),
                ..CustomDomainRegistryRead::default()
            };
        }
    };
    let mut read = CustomDomainRegistryRead::default();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|ext| ext != "json") {
            continue;
        }
        match std::fs::read(&path)
            .map_err(|e| e.to_string())
            .and_then(|bytes| {
                serde_json::from_slice::<autumn_web::custom_domain::CustomDomain>(&bytes)
                    .map_err(|e| e.to_string())
            }) {
            Ok(domain) => read.domains.push((
                domain.hostname,
                domain.tenant,
                domain.status.as_str().to_owned(),
                domain.verification_token,
            )),
            // The runtime serves the rest and refuses new domains, so count it rather than fail.
            Err(e) => read.skipped.push(format!("{}: {e}", path.display())),
        }
    }
    read.domains.sort();
    read
}

/// What `autumn doctor` could read of the on-disk custom-domain registry.
///
/// Distinguishes the three outcomes the runtime distinguishes: a directory it
/// could enumerate, a directory it could not (which stops `load()` and, with
/// it, every registration), and individual records that would not parse (which
/// the runtime skips, serving the rest).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CustomDomainRegistryRead {
    /// `(hostname, tenant, status, ownership token)` per readable record,
    /// sorted. The token is `None` on a record stored before tokens existed.
    pub domains: Vec<(String, String, String, Option<String>)>,
    /// Why the directory could not be enumerated, if it could not.
    pub unreadable: Option<String>,
    /// Records that could not be read or parsed, one message each.
    pub skipped: Vec<String>,
}

/// Most custom domains one `doctor --online` run probes.
///
/// A deployment can hold a thousand, and a DNS lookup each would turn a
/// diagnostic into a several-minute stall. The bound is stated in the check's
/// detail so an operator knows the run was partial.
pub const MAX_CUSTOM_DOMAIN_PROBES: usize = 25;

/// Thin bounded I/O wrapper: resolve `domain` and compare its addresses to this
/// host's local IPs via the pure [`grade_dns_points_here`] grader.
#[must_use]
pub fn resolve_dns_points_here(domain: &str) -> DnsPointsHere {
    use std::net::ToSocketAddrs as _;
    let resolved: Vec<std::net::IpAddr> = match (domain, 0_u16).to_socket_addrs() {
        Ok(addrs) => addrs.map(|s| s.ip()).collect(),
        Err(_) => return DnsPointsHere::Unresolved,
    };
    grade_dns_points_here(&resolved, &local_ips())
}

/// Grade a domain's resolved addresses against this host's local IPs (pure;
/// injectable for tests).
///
/// Only *public* local IPs can prove "points here": in NAT/container deployments
/// the discovered local source IP is private (RFC1918), CGNAT (100.64/10), or
/// link/unique-local while the ACME domain resolves to a public LB/elastic IP, so
/// comparing a private local IP against a public DNS result would wrongly report
/// [`DnsPointsHere::ResolvesElsewhere`] and fail `doctor --online --strict` even
/// though HTTP-01 routes fine through NAT. When no public local IP is known the
/// result is [`DnsPointsHere::LocalIpsUnknown`] (inconclusive Warn), never a hard
/// mismatch.
#[must_use]
pub(super) fn grade_dns_points_here(
    resolved: &[std::net::IpAddr],
    local_ips: &[std::net::IpAddr],
) -> DnsPointsHere {
    if resolved.is_empty() {
        return DnsPointsHere::Unresolved;
    }
    let local_public: Vec<std::net::IpAddr> = local_ips
        .iter()
        .copied()
        .filter(|ip| is_public_ip(*ip))
        .collect();
    if local_public.is_empty() {
        return DnsPointsHere::LocalIpsUnknown;
    }
    // Every resolved address must point here: the CA may pick any of them, and one this process
    // does not serve the HTTP-01 token on returns a 404.
    let unmatched: Vec<std::net::IpAddr> = resolved
        .iter()
        .copied()
        .filter(|ip| !local_public.contains(ip))
        .collect();
    if unmatched.is_empty() {
        DnsPointsHere::Matches
    } else if unmatched.len() == resolved.len() {
        DnsPointsHere::ResolvesElsewhere {
            resolved: resolved.iter().map(ToString::to_string).collect(),
        }
    } else {
        DnsPointsHere::PartialMatch {
            unmatched: unmatched.iter().map(ToString::to_string).collect(),
        }
    }
}

/// Whether `ip` is a globally-routable address a public ACME peer could see as
/// "this host". Filters out loopback, unspecified, RFC1918 private, CGNAT
/// (`100.64/10`), link-local (`169.254/16`, `fe80::/10`), and IPv6 unique-local
/// (`fc00::/7`) ranges — a source IP in any of those is a NAT/container-internal
/// address, not a public identity, so it cannot confirm or deny where the domain
/// points.
pub(super) const fn is_public_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => {
            !(v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_broadcast()
                || v4.is_unspecified()
                || is_cgnat_v4(v4))
        }
        std::net::IpAddr::V6(v6) => {
            !(v6.is_loopback()
                || v6.is_unspecified()
                || is_link_local_v6(v6)
                || is_unique_local_v6(v6))
        }
    }
}

/// CGNAT shared address space, `100.64.0.0/10` (RFC 6598): first octet `100`,
/// second octet `64..=127`.
pub(super) const fn is_cgnat_v4(v4: std::net::Ipv4Addr) -> bool {
    let o = v4.octets();
    o[0] == 100 && (o[1] & 0xc0) == 64
}

/// IPv6 link-local unicast, `fe80::/10`.
pub(super) const fn is_link_local_v6(v6: std::net::Ipv6Addr) -> bool {
    (v6.segments()[0] & 0xffc0) == 0xfe80
}

/// IPv6 unique-local addresses, `fc00::/7`.
pub(super) const fn is_unique_local_v6(v6: std::net::Ipv6Addr) -> bool {
    (v6.segments()[0] & 0xfe00) == 0xfc00
}

/// This host's local IP addresses, best-effort.
///
/// Uses a UDP "connect" trick (no packets sent) to discover the outbound source
/// address, which is the address a public peer would see for a simple setup.
/// Returns empty when it cannot be determined (NAT, no route). The pure
/// [`grade_dns_points_here`] grader filters these to *public* addresses and
/// treats an empty public set as "unknown" rather than a failure.
pub(super) fn local_ips() -> Vec<std::net::IpAddr> {
    let mut out = Vec::new();
    for target in ["8.8.8.8:80", "[2001:4860:4860::8888]:80"] {
        if let Ok(sock) = std::net::UdpSocket::bind(if target.starts_with('[') {
            "[::]:0"
        } else {
            "0.0.0.0:0"
        }) && sock.connect(target).is_ok()
            && let Ok(addr) = sock.local_addr()
        {
            let ip = addr.ip();
            if !out.contains(&ip) {
                out.push(ip);
            }
        }
    }
    out
}
