# 2026-12-30: a locale prefix skipped the client-certificate requirement

## Surface

`RequireClientCertLayer` (`crates/autumn-web/src/tls/client_auth.rs`), which
`[server.tls.client_auth] required_paths` puts in front of every route, and
locale-prefixed routing (`crates/autumn-web/src/router/locale_prefix.rs`).

Released versions 0.8.0 to 0.12.0 have the flaw. It needs the `tls` and `i18n`
features, `mode = "optional"` and `locale_prefix_enabled = true`.

## Threat model

Against an app that serves public pages in several languages and machine-only
routes from one process, a client with no certificate that can reach the
listener can call every route under `required_paths`. It adds a supported
locale to the path: `/en/internal/keys`.

The app author did what the TLS guide says: `required_paths = ["/internal/"]`
is the guide's example for a process that serves both kinds of routes. The
posture manifest lists `/internal/keys` as `mtls_required: true`, so the audit
does not show the hole.

Guards in the handler still apply: `#[secured]`, a policy, the `ClientCert`
extractor. A route that trusts `required_paths` alone is open.

## Reproduction

`crates/autumn-web/tests/integration/security/client_cert_locale_prefix.rs`,
through `TestApp` with the configuration above:

```
cargo test -p autumn-web --features test-support,i18n,tls \
  --test integration_tests client_cert_locale_prefix
```

| Request, no certificate | Before | After |
| --- | --- | --- |
| `GET /internal/keys` | 403 | 403 |
| `GET /en/internal/keys` | 200 | 403 |
| `GET /pt-BR/internal/keys` | 200 | 403 |
| `POST /en/internal/keys` | 200 | 403 |
| `GET /en/internal/%2e%2e` (runs `/internal/{id}`) | 200 | 403 |

Output: [trunk-failure.txt](trunk-failure.txt), then [after.txt](after.txt).
[live-tls.txt](live-tls.txt) has the same result on a real TLS listener.

## Root cause

With locale prefixes on, the router serves `/internal/keys` at
`/{locale}/internal/keys`, and the bare path only redirects. The layer runs
outside the locale nests and compared the prefixes with the path the client
sent. So the requirement held on the redirect and not on the handler.

## Fix

The framework gives the layer the locales that the router mounts, and the layer
also compares the path without its locale. It is in the layer, so each place
that applies the requirement has it: the main router, the static pages, the MCP
endpoint, the worker router and the dev tools.

A route that is not localized can start with a locale segment too, for example
a scoped `/en/internal`. The requirement covers it as well. That refuses more
than it must, and it lets nobody in.

## Variant sweep

Guards that compare the request path, with locale prefixes on:

| Guard | Behavior at `/en/x` | Result |
| --- | --- | --- |
| Tenancy `public_paths` | strips the locale | already covers it |
| x402 priced routes | matches the template with and without the locale | already covers it |
| CSRF, CAPTCHA and submit-token exemptions | not exempt, so checked | fails closed, unchanged |
| Maintenance bypass paths | not bypassed, so 503 | fails closed, unchanged |
| Signed webhook endpoints | no endpoint for the path, so an error | fails closed, unchanged |
| `RateLimitLayer::with_path_override` | the global budget, not the override | documented |

A rate-limit override is matched against the path as sent, as its docs say, and
the global limit still applies. The docs now name the locale case.

## Compatibility

No API change. A client with no certificate that uses such a locale path today
gets 403 now, which is what the configuration asks for. On a released version,
add the prefix to `[i18n] locale_prefix_exclude`: the route is then served only
at its own path, where the requirement holds.
