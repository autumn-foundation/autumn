### Security

- **Breaking:** an `AUTUMN_*` value that boot cannot read now stops the boot
  when it sets a security control, as the same value in `autumn.toml` does
  ([migration guide](docs/migrations/next.md#config-an-unreadable-security-value-in-the-environment-stops-the-boot)). Until now boot dropped it, so
  `AUTUMN_SERVER__TLS__KEY_EXCHANGE=post-quantum-only` (hyphens, not
  underscores) left the listener on `hybrid`. This covers the `server.tls`,
  `security`, `auth`, `session`, `cors`, `bot_protection`, `tenancy`, `cluster`
  and `iroh` sections, `actuator.sensitive` and `mail.smtp.tls`. Other sections
  keep the warning, and so does a blank value. (#4065, #4075)
