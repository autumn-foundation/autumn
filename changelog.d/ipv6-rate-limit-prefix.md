### Security

- A rate limit per client IP now counts a public IPv6 client by its /64
  network. Before, a client could send each request from another address of its
  own /64 and get a full bucket each time, so `#[throttle(key = "ip")]` and
  `[security.rate_limit]` did not limit it. The per-client quota of MCP
  background tasks had the same gap and has the same fix. IPv4, private and
  IPv4-mapped addresses still count one by one. Hosts that share one public
  IPv6 /64 now share a bucket.
