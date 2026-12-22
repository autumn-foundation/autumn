### Breaking Changes

- **Breaking:** an API token names a typed `autumn_web::auth::PrincipalId`
  (ADR 0061, stage 2a). `ApiTokenStore::{issue, verify, list}`,
  `issue_api_token`, `list_api_tokens`, `IssueTokenSpec`, `VerifiedToken`,
  `TokenMetadata` and the `ApiToken` extractor hold it. The table and JSON
  shape are unchanged ([migration guide](docs/migrations/next.md#auth-an-api-token-names-a-principalid)).

### Added

- **auth:** `PrincipalId`, the id of a user, a service or the system, with
  the `UserId` shape. `From<UserId> for PrincipalId` holds; the reverse does
  not.
