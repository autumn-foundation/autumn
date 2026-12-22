### Added

- `autumn doctor` has a `config_values` check that loads the config the way the
  app does at boot. It fails on a value boot refuses, such as
  `key_exchange = "classical"` under `[server.tls]`, and on a value of the wrong
  type in any profile the project declares. It warns on an `AUTUMN_*` value
  that boot cannot read and drops, such as
  `AUTUMN_SERVER__TLS__KEY_EXCHANGE=post-quantum-only`. Until now doctor read
  key names only and passed both. (#4072)
