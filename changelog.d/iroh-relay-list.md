### Added

- **iroh:** `[iroh] relay` takes relay URLs: one URL, comma-separated URLs,
  or a list, for example `relay = ["https://relay.example.com"]`.
  `AUTUMN_IROH__RELAY` takes comma-separated URLs, as `--iroh-relay` does.
  `relay = "custom"` with `relay_urls` still works. Do not set both.
- **iroh:** an `AUTUMN_IROH__RELAY` mode other than `custom` clears the relay
  URLs from TOML. Before, `AUTUMN_IROH__RELAY=n0` over a `custom` relay failed
  at boot.
- **doctor:** the `iroh` check fails on a `relay` that boot refuses. A warning
  also shows the relay and lookup modes.
