### Performance

- **http:** pinned sends (`pin_to`, `ssrf_safe()`, and so every outbound
  webhook delivery) reuse a kept-alive connection. Each `Client` keeps the
  pinned client of each host and checked address set, instead of building a
  new one with an empty connection pool for every send. Per request in the
  `webhook_send` bench: instructions −33%, allocations −40%, syscalls 35 → 7.
  An `https` subscriber also skips the TLS handshake on a reused connection.
