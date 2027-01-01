### Security

- **tls:** a `[server.tls.client_auth] required_paths` prefix now also covers its
  routes under a locale. With `[i18n] locale_prefix_enabled = true`, Autumn
  serves `/internal/keys` at `/en/internal/keys`, and a client with no
  certificate got an answer there, while the posture manifest listed the route
  as `mtls_required`. `mode = "required"`, `RequireClientCertLayer::new()` and
  the `ClientCert` extractor were not affected. If a client without a
  certificate uses such a path today, it now gets `403`.
