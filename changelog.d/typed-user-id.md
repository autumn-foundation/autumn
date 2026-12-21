### Breaking Changes

- **Breaking:** the session user is a typed `autumn_web::auth::UserId`
  (ADR 0061, stage 1). `PolicyContext::user_id`, `ImpersonationState`,
  `ImpersonationTarget::user_id`, `impersonator_id`, `audit_actor_id`,
  `LogFields::user_id` and `ExportManifest::user_id` hold it. The JSON shape
  is unchanged ([migration guide](docs/migrations/next.md#auth-the-session-user-is-a-userid)).

### Added

- **auth:** `UserId`, a non-validating newtype over `String` with the
  `TenantId` shape: no `Deref`, `serde(transparent)`, a `Text` column, and a
  string OpenAPI schema. `UserId::from_session` reads it from the auth
  session key.
