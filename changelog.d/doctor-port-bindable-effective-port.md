### Fixed

- `autumn doctor`'s `port_bindable` check tests the port that the app listens
  on. It read only the base `autumn.toml`, so a port from
  `AUTUMN_SERVER__PORT`, `.env`, a `[profile.<name>.server]` section or an
  `autumn-<profile>.toml` file was ignored, and doctor tested port 3000 or the
  base port instead.
