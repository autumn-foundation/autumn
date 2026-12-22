# ADR 0061: Typed Ids Beyond the Tenant

- Status: Accepted
- Date: 2026-12-19
- Deciders: Autumn maintainers
- Tags: auth, jobs, sessions, api, breaking-change

## Context

[ADR 0057](0057-typed-tenant-id.md) made the tenant id a `TenantId`. It
named the next ids that need the same treatment: user, job and plugin. The
framework still passes these as `String` or `&str`. The compiler cannot tell
them apart, so a call that swaps two of them compiles:

| Call | The two `&str` arguments |
| --- | --- |
| `InMemoryApiTokenStore::with_token` | a raw token and a principal |
| `pg_renew_claim` | a job id and a worker id |
| `experiment_bucket`, feature-flag checks | an experiment or flag key and an actor |
| `audit_actor_id` | the session and the effective user, read back as an actor |

A survey of trunk-dev on 2026-12-19 ranked each id by how much public API
names it, how often it sits next to another id in one call, and what goes
wrong when it is the wrong id:

| Rank | Id | Public surface today | Risk of a mix-up |
| --- | --- | --- | --- |
| 1 | User | `PolicyContext::user_id`, impersonation, `LogFields::user_id`, the GDPR export, billing customers | Impersonation and audit act on the wrong person |
| 2 | Principal | API tokens (`VerifiedToken`, `TokenMetadata`, `IssueTokenSpec`), `Current::actor`, `AuditEvent::actor_id`, rate-limit keys, push subscriptions, job principals | A service token read as a user, a raw token stored as a principal |
| 3 | Session | `SessionStore::{load, save, destroy}`, `Session::id` | A bearer secret in a log line |
| 4 | Job | `JobAdminBackend::{retry, discard, cancel}`, `JobAdminRecord::id` | An admin action on the wrong job |
| 5 | Extension ids | billing customer and subscription ids, webhook subscriptions, outbox messages | Narrow, crate-local |

Not typed:

- **Cell and plugin names.** They are configuration labels. No call takes
  one next to another id, so a type catches nothing.
- **Notification recipients.** `recipient_id` is the app's `BIGINT` user
  key, not the session's user id. Typing it is a separate decision about
  numeric ids.
- **Experiment and feature-flag subjects.** `assign(experiment, actor)`,
  `Assignment::actor` and `FlagConfig::actor_allowlist` name whoever is
  bucketed, often an anonymous visitor key, not a principal. The change-log
  `actor` on those stores is a free label (`"cli"`, a username). A
  `PrincipalId` there would claim more than the value holds.
- **`PushPrincipal`.** Already a newtype. It converts from `PrincipalId`
  and `UserId`, and into `PrincipalId`.
- **`RequestId`, `EventId`, `ShardId`, `SlotId`, `CertId`, `OwnerId`,
  `PlanId`, `ProviderId`, `EdgeUserId`.** Already newtypes.

## Decision

Each id above gets a newtype with the ADR 0057 shape. The ids share one
crate-private macro, `typed_id::string_id!`, so each id is a few lines and
all of them behave the same.

### Shape

The shape is the `TenantId` shape:

- A newtype over `String`. It does **not** validate. A stored column reads
  back as the type, whatever it holds.
- No `Deref`. Read it with `as_str()`, `AsRef<str>`, `Borrow<str>` or
  `Display`.
- `PartialEq` with `str`, `&str` and `String`, both ways.
- `From` each string shape, `FromStr` (infallible), and back to `String`
  from an owned or a borrowed id.
- `#[serde(transparent)]`, a `Text` column on every Diesel backend, and a
  string `OpenApiSchema` with its inventory registration.
- No `Default`. An empty id is a value a caller writes on purpose.

A secret id (the session id) adds one rule: its `Debug` prints
`<redacted>`, as the digests of
[ADR 0059](0059-secret-digest-types.md) do.

### Two ids for the people

`UserId` is the session's user: the value under the auth session key. A
`PrincipalId` is whoever a request acts as: a user, a service token
(`service:ci`) or the system. `From<UserId> for PrincipalId` holds. The
reverse does not: a service principal is never a user, so it can never be an
impersonation target or a GDPR subject.

### Staging

One PR per stage.

1. **`UserId`** (this ADR's PR). The macro, `autumn_web::auth::UserId`,
   `UserId::from_session`, `PolicyContext::user_id`, impersonation
   (`ImpersonationTarget`, `ImpersonationState`, `impersonator_id`,
   `audit_actor_id`), the log context (`set_user_id`,
   `LogFields::user_id`) and `ExportManifest::user_id`.
2. **`PrincipalId`.** Three PRs.
   - 2a: API tokens. `ApiTokenStore` takes and returns `PrincipalId`
     (`issue`, `verify`, `list`), and so do `VerifiedToken`,
     `TokenMetadata`, `IssueTokenSpec`, the `ApiToken` extractor,
     `issue_api_token` and `list_api_tokens`. The seeding builders
     (`with_token`, `from_env`) take `impl Into<PrincipalId>`.
   - 2b: the actor. `Current::actor`, `set_actor`, `with_actor` and the
     default actor, `MutationContext::actor`, `AuditEvent::actor_id`,
     `RateLimitPrincipal` and `AgentActor`. `audit_actor_id` keeps
     returning a `UserId`: it names a person, and it converts into a
     `PrincipalId` where an actor is wanted.
   - 2c: the stores. `PushSubscriptionStore` takes `&PushPrincipal`
     instead of `&str`, `StoredSubscription::principal_id` returns one, and
     `JobAdminRecord::principal_id` is an `Option<PrincipalId>`.
3. **`SessionId`.** `SessionStore` takes `&SessionId`, `Session::id`
   returns one, and its `Debug` is redacted. The edge's private
   `SessionId` becomes this type or a refinement of it.
4. **`JobId`.** Two PRs.
   - 4a: `JobAdminBackend::{retry, discard, cancel}` take `&JobId`, and
     `JobAdminRecord::id` is one. `JobId` has a `Default` (empty) because
     `JobAdminRecord` is built with `..Default::default()`.
   - 4b: the Postgres and SQLite worker internals (`pg_renew_claim`,
     `pg_ack_success`, the claim calls and their kin) take a crate-private
     `WorkerId`. A job id and a worker id then have different types, so the
     two can no longer be swapped. No public API changes.
5. **Extension crates.** Split in two.
   - **5a, billing.** `autumn_billing::{CustomerId, SubscriptionId,
     InvoiceId}` for the local ids, and `BillingStore` lookups take them.
     `CustomerRequest::user_id` is a `UserId`: it is always the bare session
     id. `Customer::user_id` stays a `String`: under tenancy it holds the
     tenant-scoped identity (`gate::scope_identity`), which is not a user id.
     The ids come from the shared macro, exported for this (see below).
   - **5b, webhooks and outbox.** `outbox::OutboxMessageId` for
     `OutboxMessage::id`, `current_message_id` and `Inbox::seen`, and
     `webhook_outbound::{WebhookSubscriptionId, WebhookDeliveryId}` for the
     subscription and delivery log ids and the handler lookups. The delivery
     id made for an outbox message is a function of the two typed ids.

Each stage changes the public API, so each one appends a section to the
migration guide.

## Consequences

- A call that swaps two ids stops compiling.
- An app that reads one of these fields as a `String` gets a compile error.
  The fix is `as_str()`, `into_string()`, or `as_ref().map(UserId::as_str)`
  in place of `as_deref()`.
- The macro is the one place to change the shape. `TenantId` is written out
  by hand. It can move onto the macro later; it has an extra `current()`
  and a `Default`.

## Alternatives

- **One `Id<T>` generic with a marker type.** Fewer impls, but the error
  messages name `Id<UserMarker>`, serde and Diesel impls need extra bounds,
  and `TenantId` already exists as a plain type. Rejected.
- **A public `string_id!`.** Apps would get the same shape for their own
  ids. Not now: an exported macro is a public API of its own. Revisit when
  an app asks. Stage 5a exports it as the hidden, semver-exempt
  `autumn_web::__string_id!`, for the workspace's extension crates only. It
  names its dependencies through `autumn_web::__private` and writes the
  Diesel impls out, so the calling crate needs no `serde`, `diesel` or
  `inventory` of its own. Rejected for the crates: one hand-written copy per
  crate, which drifts from the shape.
- **Type the user id as `i64`.** The session stores text, and apps use
  UUIDs and external subjects too. `PolicyContext::user_id_i64` stays for
  the common `BIGSERIAL` case.
