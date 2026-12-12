### Breaking Changes

- **Breaking:** a `tenant_scoped` repository with `broadcasts` publishes a
  record that has no tenant on the bare topic, not on
  `tenant:default:{topic}`. A tenant named `default` no longer shares that
  topic. Build a subscriber's topic with the new
  `autumn_web::tenancy::scoped_topic`. `DisplayTenantId` reads `None` as
  `""`. See ADR 0057
  ([migration guide](docs/migrations/next.md#tenancy-a-broadcast-with-no-tenant-uses-the-bare-topic)).
