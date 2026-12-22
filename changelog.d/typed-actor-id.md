### Breaking Changes

- **Breaking:** the acting principal is a typed `autumn_web::auth::PrincipalId`
  (ADR 0061, stage 2b). `Current::actor`, `Current::default_actor`,
  `Current::set_default_actor`, `MutationContext::actor`,
  `AuditEvent::actor_id`, `RateLimitPrincipal` and `AgentActor` hold it.
  `set_actor`, `with_actor` and `AuditEvent::new` take
  `impl Into<PrincipalId>`. Stored shapes are unchanged
  ([migration guide](docs/migrations/next.md#auth-the-acting-principal-is-a-principalid)).
