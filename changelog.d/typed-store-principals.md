### Breaking Changes

- **Breaking:** `PushSubscriptionStore::{list_for, remove}` take a
  `&PushPrincipal` instead of a `&str`, `StoredSubscription::principal_id`
  returns one, and `JobAdminRecord::principal_id` is an
  `Option<PrincipalId>` (ADR 0061, stage 2c). Stored shapes are unchanged
  ([migration guide](docs/migrations/next.md#push-and-jobs-a-stored-principal-is-typed)).

### Added

- **push:** `PushPrincipal` converts from `PrincipalId` and `UserId`, into
  `PrincipalId`, and compares with `str` and `&str`.
