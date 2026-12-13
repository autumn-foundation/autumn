//! Which requests may read the protocol (invariant I5).
//!
//! The dev server's port is the trust boundary: anything that can reach it can
//! try to read SQL, query strings and stacks. [`check`] accepts a request
//! exactly when all three rules hold:
//!
//! 1. **Host.** The `Host` header names a loopback or local-only name:
//!    `localhost`, `127.0.0.1`, `[::1]`, any `*.localhost` or `*.test` name,
//!    or a name the app lists in `[dev] devtools_allowed_hosts`. This stops
//!    DNS rebinding: a page on `evil.example` that rebinds its name to
//!    `127.0.0.1` still sends `Host: evil.example`.
//! 2. **Marker.** The request carries `X-Autumn-Devtools: 1`. A web page can
//!    only send a custom header after a CORS preflight, and the server answers
//!    every preflight with 403 and no CORS headers.
//! 3. **Origin.** `Origin` is absent, the server's own origin, or a
//!    `chrome-extension://` origin, limited to `[dev] devtools_extension_ids`
//!    when that list is not empty.
//!
//! `verification/devtools_guard.rs` proves that the decision procedure equals
//! the conjunction of the three rules; the tests below check the string
//! classification on real header values.

/// The site settings the guard reads.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GuardPolicy {
    /// Host names allowed besides the local defaults, compared without case.
    pub extra_hosts: Vec<String>,
    /// Extension ids allowed to read; empty allows any extension.
    pub extension_ids: Vec<String>,
}

/// The parts of a request the guard reads.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GuardRequest<'a> {
    /// The `Host` header (or the `:authority` of an HTTP/2 request).
    pub host: Option<&'a str>,
    /// The [`crate::protocol::HEADER`] value.
    pub marker: Option<&'a str>,
    /// The `Origin` header.
    pub origin: Option<&'a str>,
    /// The request's scheme, `http` or `https`, for the same-origin check.
    pub scheme: &'a str,
}

/// Why the guard refused a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Denial {
    /// The `Host` header is missing or not a local name.
    Host,
    /// The marker header is missing or wrong.
    Marker,
    /// The `Origin` is another site, or an extension not on the list.
    Origin,
}

impl Denial {
    /// A sentence for the 403 body. It names the rule, not the value.
    #[must_use]
    pub const fn detail(self) -> &'static str {
        match self {
            Self::Host => {
                "The Host header is not a local name. Add it to [dev] devtools_allowed_hosts \
                 to allow it."
            }
            Self::Marker => "The request lacks the X-Autumn-Devtools: 1 header.",
            Self::Origin => {
                "The Origin is neither this server nor an allowed browser extension. \
                 See [dev] devtools_extension_ids."
            }
        }
    }
}

/// The guard's decision.
pub type Verdict = Result<(), Denial>;

/// Decide whether `request` may read the protocol.
///
/// # Errors
///
/// The first rule that fails, in the order host, marker, origin.
pub fn check(policy: &GuardPolicy, request: &GuardRequest<'_>) -> Verdict {
    let Some(host) = request.host else {
        return Err(Denial::Host);
    };
    if !host_allowed(policy, host) {
        return Err(Denial::Host);
    }
    if request.marker.map(str::trim) != Some(crate::protocol::MARKER_VALUE) {
        return Err(Denial::Marker);
    }
    match request.origin {
        None => Ok(()),
        Some(origin) if origin_allowed(policy, origin, host, request.scheme) => Ok(()),
        Some(_) => Err(Denial::Origin),
    }
}

/// Whether a `Host` header value names a local host.
#[must_use]
pub fn host_allowed(policy: &GuardPolicy, host_header: &str) -> bool {
    let Some(name) = host_name(host_header) else {
        return false;
    };
    is_default_local_name(&name)
        || policy
            .extra_hosts
            .iter()
            .any(|extra| extra.trim_end_matches('.').eq_ignore_ascii_case(&name))
}

/// Whether `origin` may read, given the request's `Host` and scheme.
#[must_use]
pub fn origin_allowed(policy: &GuardPolicy, origin: &str, host_header: &str, scheme: &str) -> bool {
    if let Some(id) = origin.strip_prefix("chrome-extension://") {
        let id = id.trim_end_matches('/');
        return !id.is_empty()
            && !id.contains('/')
            && (policy.extension_ids.is_empty() || policy.extension_ids.iter().any(|a| a == id));
    }
    // Same origin: the scheme matches and the authority is the Host header.
    // Two spellings of one host (`localhost` and `127.0.0.1`) are two origins.
    origin
        .split_once("://")
        .is_some_and(|(origin_scheme, authority)| {
            origin_scheme.eq_ignore_ascii_case(scheme)
                && authority.eq_ignore_ascii_case(host_header.trim())
        })
}

/// The lower-cased host name of a `Host` header, without its port or one
/// trailing dot. `None` when the value is empty or malformed.
fn host_name(host_header: &str) -> Option<String> {
    let value = host_header.trim();
    let name = if let Some(rest) = value.strip_prefix('[') {
        // An IPv6 literal keeps its brackets: `[::1]:3000` → `[::1]`.
        let end = rest.find(']')?;
        let after = rest.get(end + 1..)?;
        if !(after.is_empty() || is_port_suffix(after)) {
            return None;
        }
        value.get(..end + 2)?
    } else {
        match value.rsplit_once(':') {
            Some((name, port)) if is_port_suffix(&format!(":{port}")) => name,
            Some(_) => return None,
            None => value,
        }
    };
    let name = name.strip_suffix('.').unwrap_or(name);
    if name.is_empty() || name.contains(['/', '@', ' ', '\\']) {
        return None;
    }
    Some(name.to_ascii_lowercase())
}

fn is_port_suffix(s: &str) -> bool {
    s.strip_prefix(':')
        .is_some_and(|port| !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()))
}

/// The names allowed with no configuration. `*.localhost` resolves to
/// loopback (RFC 6761) and `.test` is reserved for local use, so no public
/// DNS answer can point either at someone else's server.
fn is_default_local_name(name: &str) -> bool {
    matches!(name, "localhost" | "127.0.0.1" | "[::1]")
        || has_label_suffix(name, "localhost")
        || has_label_suffix(name, "test")
}

/// `name` ends in `.{suffix}` with at least one label before it.
fn has_label_suffix(name: &str, suffix: &str) -> bool {
    name.strip_suffix(suffix)
        .and_then(|rest| rest.strip_suffix('.'))
        .is_some_and(|label| !label.is_empty() && !label.ends_with('.'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req<'a>(host: &'a str, origin: Option<&'a str>) -> GuardRequest<'a> {
        GuardRequest {
            host: Some(host),
            marker: Some("1"),
            origin,
            scheme: "http",
        }
    }

    #[test]
    fn local_hosts_with_and_without_ports_pass() {
        let p = GuardPolicy::default();
        for host in [
            "localhost",
            "localhost:3000",
            "LOCALHOST:3000",
            "127.0.0.1:8080",
            "[::1]:3000",
            "[::1]",
            "app.localhost:3000",
            "myapp.test",
            "a.b.test:443",
            "localhost.",
        ] {
            assert_eq!(check(&p, &req(host, None)), Ok(()), "{host}");
        }
    }

    #[test]
    fn other_hosts_fail_including_rebinding_names() {
        let p = GuardPolicy::default();
        for host in [
            "evil.example",
            "evil.example:3000",
            "localhost.evil.example",
            "test",
            "notlocalhost",
            ".localhost",
            "x..test",
            "127.0.0.2",
            "[::2]:3000",
            "localhost:3000x",
            "localhost:",
            "user@localhost",
            "",
            "[::1",
        ] {
            assert_eq!(check(&p, &req(host, None)), Err(Denial::Host), "{host:?}");
        }
    }

    #[test]
    fn a_missing_host_fails() {
        let request = GuardRequest {
            host: None,
            marker: Some("1"),
            origin: None,
            scheme: "http",
        };
        assert_eq!(check(&GuardPolicy::default(), &request), Err(Denial::Host));
    }

    #[test]
    fn configured_hosts_pass_without_case() {
        let p = GuardPolicy {
            extra_hosts: vec!["MyApp.Internal".into()],
            extension_ids: vec![],
        };
        assert_eq!(check(&p, &req("myapp.internal:3000", None)), Ok(()));
        assert_eq!(check(&p, &req("other.internal", None)), Err(Denial::Host));
    }

    #[test]
    fn the_marker_is_required_and_exact() {
        let p = GuardPolicy::default();
        for marker in [None, Some("0"), Some("true"), Some("")] {
            let request = GuardRequest {
                host: Some("localhost:3000"),
                marker,
                origin: None,
                scheme: "http",
            };
            assert_eq!(check(&p, &request), Err(Denial::Marker), "{marker:?}");
        }
    }

    #[test]
    fn same_origin_and_extensions_pass_other_origins_fail() {
        let p = GuardPolicy::default();
        let host = "localhost:3000";
        assert_eq!(check(&p, &req(host, Some("http://localhost:3000"))), Ok(()));
        assert_eq!(
            check(&p, &req(host, Some("chrome-extension://abcdefghijklmnop"))),
            Ok(())
        );
        for origin in [
            "https://localhost:3000",
            "http://localhost:3001",
            "http://127.0.0.1:3000",
            "https://evil.example",
            "null",
            "chrome-extension://",
            "chrome-extension://a/b",
            "moz-extension://abc",
        ] {
            assert_eq!(
                check(&p, &req(host, Some(origin))),
                Err(Denial::Origin),
                "{origin}"
            );
        }
    }

    #[test]
    fn a_pinned_extension_list_admits_only_its_ids() {
        let p = GuardPolicy {
            extra_hosts: vec![],
            extension_ids: vec!["good".into()],
        };
        let host = "localhost:3000";
        assert_eq!(
            check(&p, &req(host, Some("chrome-extension://good"))),
            Ok(())
        );
        assert_eq!(
            check(&p, &req(host, Some("chrome-extension://bad"))),
            Err(Denial::Origin)
        );
    }

    #[test]
    fn every_denial_has_a_detail() {
        for d in [Denial::Host, Denial::Marker, Denial::Origin] {
            assert!(!d.detail().is_empty());
        }
    }
}
