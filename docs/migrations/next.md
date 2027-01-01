# Migrating to the next Autumn release (rolling draft)

> **Rolling draft.** This is the in-flight guide for the changes that are not
> released yet. Every PR that lands a breaking change appends a section here
> and links this file from its changelog note — which is a file under
> [`changelog.d/`](../../changelog.d/README.md), not a line in
> [`CHANGELOG.md`](../../CHANGELOG.md). At release time the file is renamed to
> `docs/migrations/<version>.md`, its version placeholders are filled in, and
> the index in [`README.md`](README.md) is updated — see
> [`docs/release-checklist.md`](../release-checklist.md), *Migration Guide
> Gate*.
>
> The `{X.Y.Z}` placeholders below are deliberate: the gate treats `next.md` as
> a draft and accepts them (and empty sections) here, so nothing has to be
> invented for a release that has no changes yet.

## At a glance

- **Old version:** `autumn-web {X.Y.Z}`
- **New version:** `autumn-web {X.Z.0}`
- **Expected upgrade effort:** {S / M / L — one paragraph of context}
- **MSRV delta:** `{old MSRV}` → `{new MSRV}` ({reason, or "unchanged"})
- **Carried dependency majors:** {e.g. `axum 0.8 → 0.9`, `diesel 2 → 3`,
  or "none"}

## Summary

One paragraph describing *why* this release is major. Prefer "we want
these properties, and they required breaking change `X`" over a list of
unrelated removals.

Link to the [CHANGELOG entry](../../CHANGELOG.md) for the release for the
full commit-level picture.

## Before you start

- Pin your existing version (`autumn-web = "={X.Y.Z}"`) and commit.
- Run `cargo update` *before* the upgrade so the subsequent diff is just
  the major bump.
- Make sure your test suite is green on the old version. You will want
  the safety net.

## Step-by-step

1. **Run `autumn upgrade`** — *before* the dependency bump. The release it
   migrates from is the one your `Cargo.toml` still records, so bumping first
   leaves nothing in range. It previews every mechanical change this release
   can apply to your own source — a per-file diff plus a count of affected
   sites — and writes nothing; re-run with `--apply` to take them. Anything it
   cannot safely rewrite is listed with `file:line` and a link to the guide
   section that explains it.

   ```bash
   cargo install autumn-cli --version {X.Z.0}
   autumn upgrade            # preview
   autumn upgrade --apply    # take it
   ```

2. **Bump the dependency.**
   ```toml
   # Cargo.toml
   [dependencies]
   autumn-web = "{(X+1).0}"
   ```

3. **Run `cargo check`.** Work through the compiler errors section by
   section using the cheat sheet below. Only the changes labelled `review` or
   `manual` above should still need you.

4. **Apply configuration changes** (see
   [Configuration changes](#configuration-changes)).

5. **Run the test suite.**

6. **Run the application locally** and exercise each feature at least
   once. Pay attention to the [Behavior changes](#behavior-changes)
   section.

## Breaking changes

Repeat the block below for each breaking change. Keep changes grouped by
area (routing / config / database / …) so readers can skip to what they
care about.

### Scheduler: a cron pattern the parser guessed at is now an error

**Why:** `#[scheduled(cron = "...")]` uses `croner` 5.1. Older releases
accepted patterns that ran at times nobody asked for.

**You are affected if** a cron pattern has one of these forms
([croner's changelog](https://github.com/Hexagon/croner-rust/blob/main/CHANGELOG.md)
has the full list):

| Pattern | Before | After |
| --- | --- | --- |
| A weekday or month name in another field, such as `0 0 0 * * JAN` | read as its number | error |
| A name joined to other text, such as `SUN6` or `*/FRI` | read as another number | error |
| `L` alone in the day-of-week field | dropped | error |
| An empty list entry, such as `1,,2` | skipped | error |
| Text after `W` in the day-of-month field, such as `15W5` | dropped | error |
| `SUN-SUN` in the day-of-week field | every day | Sundays |
| `L` and `LW` together in the day-of-month field | the last weekday only | both days |
| A wildcard step in the year field, such as `*/2` | odd years | even years |

Write the time you want in each field. To keep odd years, give a range, such
as `1971-5000/2`.

**Automation:** `manual`. The scheduler reports a pattern it cannot parse.

### Tenancy: public tenant fields hold `TenantId`

**Why:** the last stage of [ADR 0057](../adr/0057-typed-tenant-id.md). The
remaining public fields that name a tenant take the same type as the
`Tenant` extractor.

**You are affected if you read or build** `SearchDocument::tenant_id`,
`LedgerRevision::tenant_id`, `LogFields::tenant_id` or
`tenant_cell::QuotaExceeded::tenant_id`. Their JSON shape does not change.
`set_tenant_id("")` now leaves the log context's tenant unset, as no tenant.

| Field | Before | After |
| --- | --- | --- |
| `SearchDocument::tenant_id` | `Option<String>` | `Option<TenantId>` |
| `LedgerRevision::tenant_id` | `Option<String>` | `Option<TenantId>` |
| `LogFields::tenant_id` | `Option<String>` | `Option<TenantId>` |
| `QuotaExceeded::tenant_id` | `String` | `TenantId` |

**Before (`{X.Y}`):**

```rust,ignore
let tenant: Option<&str> = document.tenant_id.as_deref();
```

**After (`{(X+1).0}`):**

```rust,ignore
let tenant: Option<&str> = document.tenant_id.as_ref().map(TenantId::as_str);
```

**Automation:** `manual` — the compiler names each site. `TenantId` has no
`Deref`, so `as_deref()` becomes `as_ref().map(TenantId::as_str)`.

### Auth: the session user is a `UserId`

**Why:** stage 1 of [ADR 0061](../adr/0061-typed-ids-beyond-tenant.md). A
user id no longer passes for any other string, so a call that swaps it with
another id does not compile.

**You are affected if you read or build** `PolicyContext::user_id`,
`ImpersonationTarget::user_id`, `ImpersonationState`, `impersonator_id`,
`audit_actor_id`, `LogFields::user_id` or `ExportManifest::user_id`. Their
JSON shape does not change. `set_user_id`, `ImpersonationTarget::new` and
`ExportArchive::new` still take a `&str` or a `String`.

| Item | Before | After |
| --- | --- | --- |
| `PolicyContext::user_id` | `Option<String>` | `Option<UserId>` |
| `ImpersonationTarget::user_id()` | `&str` | `&UserId` |
| `ImpersonationState::{impersonator_id, effective_user_id}` | `String` | `UserId` |
| `impersonator_id(..)` | `Option<String>` | `Option<UserId>` |
| `audit_actor_id(session, ..)` | takes `&str`, returns `String` | takes `&UserId`, returns `UserId` |
| `LogFields::user_id` | `Option<String>` | `Option<UserId>` |
| `ExportManifest::user_id` | `String` | `UserId` |

**Before (`{X.Y}`):**

```rust,ignore
let me: Option<&str> = ctx.user_id.as_deref();
let user_id: Option<String> = session.get("user_id").await;
let actor: String = audit_actor_id(&session, &user_id?).await;
```

**After (`{(X+1).0}`):**

```rust,ignore
use autumn_web::auth::UserId;

let me: Option<&str> = ctx.user_id.as_ref().map(UserId::as_str);
let user_id: Option<UserId> = UserId::from_session(&session, "user_id").await;
let actor: UserId = audit_actor_id(&session, &user_id?).await;
```

**Automation:** `manual`. The compiler names each site. `UserId` has no
`Deref`, so `as_deref()` becomes `as_ref().map(UserId::as_str)`.
`ctx.user_id_i64()` is unchanged.

### Auth: an API token names a `PrincipalId`

**Why:** stage 2a of [ADR 0061](../adr/0061-typed-ids-beyond-tenant.md).
`issue(principal)` and `revoke(raw_token)` both took a `&str`, so a raw token
passed where a principal belongs compiled. A `UserId` converts into a
`PrincipalId`; a service principal (`service:ci`) does not become a user.

**You are affected if you implement `ApiTokenStore`**, or call `issue`,
`verify`, `list`, `issue_api_token` or `list_api_tokens`, or build or read
`IssueTokenSpec`, `VerifiedToken`, `TokenMetadata` or `ApiToken`. The
`api_tokens` table and the JSON shape do not change.
`InMemoryApiTokenStore::with_token`, `with_scoped_token` and `from_env` still
take a `&str`.

| Item | Before | After |
| --- | --- | --- |
| `ApiTokenStore::issue`, `list`; `issue_api_token`, `list_api_tokens` | `principal_id: &str` | `principal_id: &PrincipalId` |
| `ApiTokenStore::verify` | `Option<String>` | `Option<PrincipalId>` |
| `IssueTokenSpec::principal_id` | `&'a str` | `&'a PrincipalId` |
| `VerifiedToken::principal_id`, `TokenMetadata::principal_id` | `String` | `PrincipalId` |
| `ApiToken` | `ApiToken(pub String)` | `ApiToken(pub PrincipalId)` |

**Before (`{X.Y}`):**

```rust,ignore
let raw = issue_api_token(&store, "service:ci").await?;
async fn whoami(ApiToken(principal): ApiToken) -> String { principal }
```

**After (`{(X+1).0}`):**

```rust,ignore
use autumn_web::auth::PrincipalId;

let raw = issue_api_token(&store, &PrincipalId::new("service:ci")).await?;
async fn whoami(ApiToken(principal): ApiToken) -> String { principal.into_string() }
```

**Automation:** `manual`. The compiler names each site. A custom
`ApiTokenStore` changes `&'a str` to `&'a PrincipalId` in `issue` and `list`,
and returns `Option<PrincipalId>` from `verify`.

### Auth: the acting principal is a `PrincipalId`

**Why:** stage 2b of [ADR 0061](../adr/0061-typed-ids-beyond-tenant.md).
The actor that audit events, versioned rows and the rate limiter record is a
user, a service or the system. It was a bare `String`, so any string compiled
where the actor belongs.

**You are affected if you read or set the current actor**, build an
`AuditEvent`, read `MutationContext::actor`, or insert `RateLimitPrincipal` or
`AgentActor` yourself. The stored shapes (audit rows, version entries, JSON)
do not change. `set_actor`, `with_actor` and `AuditEvent::new` take
`impl Into<PrincipalId>`, so a `&str`, a `String` or a `UserId` still works.

| Item | Before | After |
| --- | --- | --- |
| `Current::actor()`, `Current::default_actor()` | `Option<String>` | `Option<PrincipalId>` |
| `Current::set_default_actor(..)` | `Option<String>` | `Option<PrincipalId>` |
| `MutationContext::actor` | `Option<String>` | `Option<PrincipalId>` |
| `AuditEvent::actor_id` | `String` | `PrincipalId` |
| `RateLimitPrincipal` | `RateLimitPrincipal(pub String)` | `RateLimitPrincipal(pub PrincipalId)` |
| `AgentActor` | `AgentActor(pub String)` | `AgentActor(pub PrincipalId)` |

**Before (`{X.Y}`):**

```rust,ignore
let actor = Current::actor().unwrap_or_else(|| "unknown".to_string());
req.extensions_mut().insert(RateLimitPrincipal(user_id.to_string()));
```

**After (`{(X+1).0}`):**

```rust,ignore
use autumn_web::auth::PrincipalId;

let actor = Current::actor().unwrap_or_else(|| PrincipalId::new("unknown"));
req.extensions_mut().insert(RateLimitPrincipal(user_id.to_string().into()));
```

**Automation:** `manual`. The compiler names each site. Where a `String` is
needed, call `.into_string()`; where a `&str` is needed, call `.as_str()`.

### Push and jobs: a stored principal is typed

**Why:** stage 2c of [ADR 0061](../adr/0061-typed-ids-beyond-tenant.md).
`PushSubscriptionStore::remove(endpoint, principal)` took two `&str`s, so the
two could be swapped and still compile.

**You are affected if you implement `PushSubscriptionStore`**, call
`StoredSubscription::principal_id`, or read `JobAdminRecord::principal_id`.
The `push_subscriptions` table and the job payload keys do not change.
`PushPrincipal` now converts from `PrincipalId` and `UserId`, and into
`PrincipalId`, and compares with a `&str`.

| Item | Before | After |
| --- | --- | --- |
| `PushSubscriptionStore::list_for` | `principal_id: &str` | `principal_id: &PushPrincipal` |
| `PushSubscriptionStore::remove` | `principal_id: Option<&str>` | `principal_id: Option<&PushPrincipal>` |
| `StoredSubscription::principal_id()` | `&str` | `&PushPrincipal` |
| `JobAdminRecord::principal_id` | `Option<String>` | `Option<PrincipalId>` |

**Before (`{X.Y}`):**

```rust,ignore
async fn list_for(&self, principal_id: &str) -> Result<Vec<StoredSubscription>, PushError> {
    self.by_principal(principal_id).await
}
```

**After (`{(X+1).0}`):**

```rust,ignore
async fn list_for(
    &self,
    principal_id: &PushPrincipal,
) -> Result<Vec<StoredSubscription>, PushError> {
    self.by_principal(principal_id.as_str()).await
}
```

**Automation:** `manual`. The compiler names each site. Call `.as_str()`
where the backend needs text.

### Billing: local customer, subscription and invoice ids are typed

**Why:** stage 5 of [ADR 0061](../adr/0061-typed-ids-beyond-tenant.md). A
local id no longer passes for a provider id or for another kind of local id,
so a call that swaps them does not compile.

**You are affected if you implement `BillingStore`, or read or build** a
billing record's local ids. Their JSON shape and their columns do not change.
Every constructor and `with_subscription` still take a `&str` or a `String`.

| Item | Before | After |
| --- | --- | --- |
| `Customer::id`, `CustomerUpsert::new_id` | `String` | `CustomerId` |
| `Subscription::id`, `SubscriptionUpsert::new_id` | `String` | `SubscriptionId` |
| `Invoice::id`, `InvoiceUpsert::new_id`, `DunningAttempt::invoice_id` | `String` | `InvoiceId` |
| every `customer_id` field | `String` | `CustomerId` |
| every local `subscription_id` field | `Option<String>` | `Option<SubscriptionId>` |
| `CustomerRequest::local_customer_id`, `CheckoutRequest::local_customer_id` | `String` | `CustomerId` |
| `CustomerRequest::user_id` | `String` | `autumn_web::auth::UserId` |
| `CheckoutSnapshot::local_customer_ref` | `Option<String>` | `Option<CustomerId>` |
| `DunningRetryArgs::invoice_id` | `String` | `InvoiceId` |
| `BillingStore` lookups by a local id | `&str` | `&CustomerId`, `&SubscriptionId` or `&InvoiceId` |

`Customer::user_id` stays a `String`: under tenancy it holds the
tenant-scoped identity from `gate::scope_identity`, not a bare `UserId`.

**Before (`{X.Y}`):**

```rust,ignore
fn customer_by_id<'a>(&'a self, id: &'a str) -> StoreFuture<'a, Option<Customer>> {
    /* ... */
}
let row = store.invoice_by_id(&dunning.invoice_id).await?;
```

**After (`{(X+1).0}`):**

```rust,ignore
use autumn_billing::CustomerId;

fn customer_by_id<'a>(&'a self, id: &'a CustomerId) -> StoreFuture<'a, Option<Customer>> {
    /* ... */
}
let row = store.invoice_by_id(&dunning.invoice_id).await?;
```

**Automation:** `manual`. The compiler names each site. A store keyed by
`String` reads with `id.as_str()`. A literal in a test becomes
`&"inv_1".into()`.

### Outbox and outbound webhooks: message, subscription and delivery ids are typed

**Why:** stage 5b of [ADR 0061](../adr/0061-typed-ids-beyond-tenant.md). An
outbox message id, a webhook subscription id and a delivery log id no longer
pass for one another.

**You are affected if you implement `OutboundWebhookHandler`, call
`Inbox::seen` or `current_message_id`, or read or build** an
`OutboxMessage`, a `WebhookSubscription` or a `WebhookDeliveryLog`. Their
JSON shape and their columns do not change.

| Item | Before | After |
| --- | --- | --- |
| `OutboxMessage::id` | `String` | `outbox::OutboxMessageId` |
| `outbox::current_message_id()` | `Option<String>` | `Option<OutboxMessageId>` |
| `Inbox::seen(conn, message_id)` | `&str` | `&OutboxMessageId` |
| `Outbox::{write, enqueue_job, deliver_mail, dispatch_webhook}`, `WebhookOutboundManager::dispatch_in_tx` return | `String` | `OutboxMessageId` |
| `WebhookSubscription::id`, `WebhookDeliveryLog::subscription_id` | `String` | `webhook_outbound::WebhookSubscriptionId` |
| `WebhookDeliveryLog::id` | `String` | `webhook_outbound::WebhookDeliveryId` |
| `OutboundWebhookHandler::{get_subscription, reset_subscription_failures, reactivate_failed_subscription}` | `&str` | `&WebhookSubscriptionId` |
| `OutboundWebhookHandler::get_delivery_log` | `&str` | `&WebhookDeliveryId` |

`OutboxMessage::new` still takes a `&str` or a `String`.

**Before (`{X.Y}`):**

```rust,ignore
let sub = WebhookSubscription { id: "sub_1".to_owned(), /* ... */ };
if Inbox::new("ledger").seen(conn, "m1").await? { /* ... */ }
```

**After (`{(X+1).0}`):**

```rust,ignore
let sub = WebhookSubscription { id: "sub_1".into(), /* ... */ };
if Inbox::new("ledger").seen(conn, &"m1".into()).await? { /* ... */ }
```

**Automation:** `manual`. The compiler names each site. `seen(conn,
&message.id)` compiles unchanged.

### Auth: password digests are `PasswordDigest`

**Why:** an attacker can crack a digest offline if it is in a JSON body or a
log line. The secret types have no `Serialize` and a redacted `Debug`, so the
leak is a build error.

**You are affected if you call** `hash_password` or `verify_password`, or if a
`#[model]` field has the type `PasswordDigest` or `TokenDigest`.

| Item | Before | After |
| --- | --- | --- |
| `hash_password` returns | `AutumnResult<String>` | `AutumnResult<PasswordDigest>` |
| `verify_password` digest argument | `&str` | `&PasswordDigest` |
| `#[model]` digest field without `#[private]` | compiles | build error |

**Before (`{X.Y}`):**

```rust,ignore
pub struct User {
    pub password_digest: String,
}

let digest: String = hash_password(&password).await?;
let ok = verify_password(&password, &user.password_digest).await?;
let ok = verify_password(&password, DUMMY_HASH).await?;
```

**After (`{(X+1).0}`):**

```rust,ignore
use autumn_web::auth::PasswordDigest;

pub struct User {
    #[private]
    pub password_digest: PasswordDigest,
}

let digest: PasswordDigest = hash_password(&password).await?;
let ok = verify_password(&password, &user.password_digest).await?;
let ok = verify_password(&password, &PasswordDigest::new(DUMMY_HASH)).await?;
```

The column stays `Text`. No migration is necessary. To keep a `String` field,
wrap it: `PasswordDigest::new(user.password_hash.clone())`. To write a digest
on purpose, call `expose_secret()`.

These also changed: `Debug` of `ApiToken`, `RememberCredential`,
`RememberRecord`, `CsrfToken`, `SubmitToken` and `OAuth2Callback` prints
`<redacted>`. A `#[private]` column is redacted in the model `Debug` and is
not a `?filter[..]` or `?sort=` key of the generated `list()`.

**Automation:** `manual` — the compiler names each site. The fix is a type
change on a field, or a `PasswordDigest::new` wrap at a call site.

### Sessions: the session id is a `SessionId`

**Why:** stage 3 of [ADR 0061](../adr/0061-typed-ids-beyond-tenant.md).
A session id is a bearer secret. As a `String` it printed in full from any
`{:?}`, including `Session`'s own debug text and a rotation event.
`SessionId`'s `Debug` prints `SessionId(<redacted>)`, and it has no
`Display` or `Serialize`.

**You are affected if you implement `SessionStore`**, call `Session::id`, or
read a `SessionRotation`. The cookie and the stored keys do not change.
`RedisStore` error text names the key prefix only.

| Item | Before | After |
| --- | --- | --- |
| `SessionStore::{load, save, destroy}` | `id: &str` | `id: &SessionId` |
| `Session::id()` | `String` | `SessionId` |
| `SessionRotation::{old_id, new_id}` | `String` | `SessionId` |
| `SessionRotation::earlier_ids` | `Vec<String>` | `Vec<SessionId>` |
| `edge_support::SessionId` | its own opaque type | re-export of `session::SessionId` |

**Before (`{X.Y}`):**

```rust,ignore
async fn load(&self, id: &str) -> Result<Option<HashMap<String, String>>, SessionStoreError> {
    self.get(id).await
}
```

**After (`{(X+1).0}`):**

```rust,ignore
use autumn_web::session::SessionId;

async fn load(&self, id: &SessionId) -> Result<Option<HashMap<String, String>>, SessionStoreError> {
    self.get(id.as_str()).await
}
```

**Automation:** `manual`. The compiler names each site. Call `.as_str()`
where text is needed, and `.into_string()` for an owned `String`. A test
that seeds `MemoryStore` passes `&"sid".into()`.

### Models: `#[model]` adds a column const for each field

**Why:** `Post::votes` is the Diesel column, so a typed query names it with
no import, and a wrong value type does not compile.

**You are affected if** a model has an inherent method or const with the
name of one of its fields. The build fails with `E0592: duplicate
definitions`.

**Before (`{X.Y}`):**

```rust,ignore
#[autumn_web::model(table = "users")]
pub struct User {
    #[id]
    pub id: i64,
    pub role: String,
}

impl User {
    pub fn role(&self) -> Role {
        Role::parse(&self.role)
    }
}
```

**After (`{(X+1).0}`):** rename the method, or put `#[no_column_const]` on
the field. The other fields keep their consts.

```rust,ignore
#[autumn_web::model(table = "users")]
pub struct User {
    #[id]
    pub id: i64,
    #[no_column_const]
    pub role: String,
}
```

To turn the consts off for all fields, use
`#[model(table = "users", column_consts = false)]`.

**Automation:** `manual` — the fix is a choice: rename the method or put
`#[no_column_const]` on the field. The compiler names each clash.

### Jobs: the job admin takes a `JobId`

**Why:** stage 4 of [ADR 0061](../adr/0061-typed-ids-beyond-tenant.md).
`retry`, `discard` and `cancel` took a `&str`, so a job name or a queue name
passed by mistake compiled.

**You are affected if you implement `JobAdminBackend`**, call `retry`,
`discard` or `cancel`, or read or build a `JobAdminRecord`. Ids and the JSON
shape do not change.

| Item | Before | After |
| --- | --- | --- |
| `JobAdminBackend::{retry, discard, cancel}` | `id: &str` | `id: &JobId` |
| `JobAdminRecord::id` | `String` | `JobId` |

**Before (`{X.Y}`):**

```rust,ignore
fn retry(&self, id: &str) -> JobAdminFuture<'_, ()> {
    let id = id.to_owned();
    Box::pin(async move { self.requeue(&id).await })
}
```

**After (`{(X+1).0}`):**

```rust,ignore
use autumn_web::job::JobId;

fn retry(&self, id: &JobId) -> JobAdminFuture<'_, ()> {
    let id = id.as_str().to_owned();
    Box::pin(async move { self.requeue(&id).await })
}
```

**Automation:** `manual`. The compiler names each site. A record literal
takes `id: "job-1".into()`.

### Validation: `Valid<T>` inputs declare who may submit them

**Why:** a route guard says who may call a route. Nothing said who may send
its payload, so an admin-only input type could be reused on a `#[public]`
route. Now each input type declares a level, and a route with a weaker guard
does not compile.

**You are affected if you use** `Valid<Json<T>>`, `Valid<Form<T>>` or
`Valid<Query<T>>`. The build fails. An axum `Handler` error comes first.
The second error names the type:
``error[E0277]: `T` does not declare who may submit it``.

**Before (`{X.Y}`):**

```rust,ignore
#[derive(Deserialize, Validate)]
struct NewPost { title: String }

#[post("/posts")]
#[secured]
async fn create(Valid(Json(post)): Valid<Json<NewPost>>) -> &'static str { "ok" }
```

**After (`{(X+1).0}`):**

```rust,ignore
#[derive(Deserialize, Validate, Input)]
#[input(submit = secured)]
struct NewPost { title: String }

#[post("/posts")]
#[secured]
async fn create(Valid(Json(post)): Valid<Json<NewPost>>) -> &'static str { "ok" }
```

Pick the level that matches the expected callers. The levels are `public`,
`secured`, `secured("role", …)` and `authorize("action", resource = Type)`.
Use `unchecked, reason = "…"` only when a guard that the macro cannot see
does the work. Examples are a tower layer, a header check and a webhook
signature. `#[model]` generates `NewX` and `UpdateX`. Write an
`impl SubmitAuthority` for them next to the model. See
[Who may submit an input](../guide/forms.md#who-may-submit-an-input).

**Automation:** `manual` — the level is a security decision that no codemod
can make. The compiler names each type without a declaration, and each
route whose guard is weaker than the level.

### Config: an unreadable security value in the environment stops the boot

**Why:** boot printed a warning and kept the old value, so
`AUTUMN_SERVER__TLS__KEY_EXCHANGE=post-quantum-only` left the listener on
`hybrid` (#4065). The same value in `autumn.toml` always stopped the boot.

**You are affected if** an `AUTUMN_*` variable for one of these holds a value
that Autumn cannot read: `server.tls`, `security`, `auth`, `session`, `cors`,
`bot_protection`, `tenancy`, `cluster`, `iroh`, `actuator.sensitive`,
`mail.smtp.tls`. A boolean is `true`, `false`, `1` or `0`, so `yes` and `on`
now stop the boot. A blank value still gets the warning and is dropped.

**Before (`{X.Y}`):**

```text
Warning: AUTUMN_SESSION__SECURE="yes" is not valid (expected true/false), ignoring
```

**After (`{(X+1).0}`):**

```text
configuration error: AUTUMN_SESSION__SECURE="yes" is not valid (expected true/false)
```

**Automation:** `manual` — run `autumn doctor` in the deploy environment. Its
`config_values` check fails on each such value. Fix the value or unset it.

`AutumnConfig::apply_env_overrides_with_env` cannot fail, and it still warns.

### Config: an unknown `jobs.backend` stops the boot

**Why:** a misspelt name such as `"postgresql"` started the in-memory `local`
queue, so queued jobs were lost at the next restart ([#4199](https://github.com/autumn-foundation/autumn/issues/4199)).
The other backend keys already refuse an unknown name.

**You are affected if** `jobs.backend` or `AUTUMN_JOBS__BACKEND` is not exactly
`local`, `postgres`, `redis` or `sqlite`. A blank `AUTUMN_JOBS__BACKEND` does
not stop the boot. It gets a warning, and the value from `autumn.toml` stays.

**Before (`{X.Y}`):**

```text
WARN unknown jobs backend; falling back to local backend backend=postgresql
```

**After (`{(X+1).0}`):**

```text
unknown variant `postgresql`, expected one of `local`, `postgres`, `redis`, `sqlite`
```

Write the name of the backend you want. To keep the queue that ran until now,
write `local`.

**Automation:** `manual` — only you know which backend you meant. Run
`autumn doctor`: its `config_values` check fails on an unknown name.

### Search: rebuild each Postgres index

`PostgresSearchStore` now splits documents and queries into words at every
character that is not a letter or a digit. Before, Postgres kept an email, a
host name, a path, a URL or a version string as one word, so `support` did not
find `support@example.com` ([#4054](https://github.com/autumn-foundation/autumn/issues/4054)).

No code changes. Rows written by an older release keep their old words until
they are indexed again. Until then, a query for a whole compound such as
`support@example.com` does not find them. Queries for plain words are not
affected. Run this once, after you deploy:

```bash
autumn search reindex --profile prod
```

`--purge` is not necessary. Apps on `MemorySearchBackend` need no change.

**Automation:** `manual` — the change is in stored data, not in source code.

### Repositories: replace the delete trigger of each `position` list on Postgres

One `DELETE` that removed two or more rows of a `position` list left a gap in
the list, so **Move up** and **Move down** could change nothing that the user
sees ([#4300](https://github.com/autumn-foundation/autumn/issues/4300)). This
happened with `on_delete = delete_all`, with a foreign key that has
`ON DELETE CASCADE`, and with your own SQL. A bulk soft delete in one `UPDATE`
had the same fault.

The generator now writes a delete trigger that runs once for each statement.
The trigger is in the migration of your app, so an existing app needs a new
migration. SQLite is not affected, and no Rust code changes.

Create one for each table with a `position` column:

```bash
autumn generate migration fix_cards_rank_compact
```

Put this in its `up.sql`. Replace `cards`, `rank` and `board_id` (the scope
column) with your names, also inside the function names. The last statement
closes the gaps that are there now.

```sql
CREATE OR REPLACE FUNCTION cards_rank_compact() RETURNS TRIGGER AS $$
DECLARE
  autumn_gap RECORD;
BEGIN
  FOR autumn_gap IN SELECT "board_id" AS list, MIN("rank") AS first FROM autumn_removed GROUP BY "board_id" ORDER BY hashtext("board_id"::text), "board_id" LOOP
    PERFORM pg_advisory_xact_lock(hashtext('cards_rank_assign'), hashtext(autumn_gap.list::text));
    UPDATE "cards" SET "rank" = autumn_kept.place FROM (
      SELECT id, autumn_gap.first + ROW_NUMBER() OVER (ORDER BY "rank", id) - 1 AS place
      FROM "cards" WHERE "board_id" = autumn_gap.list AND "rank" >= autumn_gap.first
    ) AS autumn_kept WHERE "cards".id = autumn_kept.id AND "cards"."rank" <> autumn_kept.place;
  END LOOP;
  RETURN NULL;
END;
$$ LANGUAGE plpgsql;
DROP TRIGGER cards_rank_compact_trg ON "cards";
CREATE TRIGGER cards_rank_compact_trg AFTER DELETE ON "cards" REFERENCING OLD TABLE AS autumn_removed FOR EACH STATEMENT EXECUTE FUNCTION cards_rank_compact();

UPDATE "cards" SET "rank" = kept.place FROM (
  SELECT id, ROW_NUMBER() OVER (PARTITION BY "board_id" ORDER BY "rank", id) - 1 AS place FROM "cards"
) AS kept WHERE "cards".id = kept.id AND "cards"."rank" <> kept.place;
```

The `down.sql` can stay empty: the first migration drops the function with the
table.

For a list with no scope, or a table with `--soft-delete`, the SQL differs.
Generate the same model with the new CLI in a scratch app, and copy these
parts from its `up.sql`:

- The function `cards_rank_compact` and its trigger. Drop the old trigger
  first, as above.
- For a soft-delete table, also the function `cards_rank_compact_soft`. Its
  trigger does not change.

Change each `CREATE FUNCTION` to `CREATE OR REPLACE FUNCTION`. In the last
statement, leave out `PARTITION BY "board_id"` for a list with no scope, and
add `WHERE deleted_at IS NULL` after `FROM "cards"` for a soft-delete table.

**Automation:** `manual` — the change is in the database, not in source code.

### Models: `list()` ignores `?sort=` and `?filter[..]` on a `#[serde(skip)]` column

**Why:** A visitor chooses these keys. A member who could write the hidden
column in a row of their own could read the values of other rows from the
order of the list, one character at a time.

**You are affected if** a `#[model]` column has `#[serde(skip)]` or
`#[serde(skip_serializing)]`, and a `ListQuery` names that column in `sort` or
`filter[..]`. This includes a `ListQuery` that your own code builds. The key is
now ignored, like an unknown one, and nothing fails: **a `filter` on such a
column no longer narrows the list.** `#[private]` columns have the same rule.

**Before (`{X.Y}`):**

```rust,ignore
// `org_id` has `#[serde(skip)]`
let query = ListQuery::new(None, SortDir::Asc, &[("org_id", "7")]);
let page = repo.list(&query, &page_req).await?;
```

**After (`{(X+1).0}`):** put a condition of your own on the repository query,
not in a `ListQuery`.

```rust,ignore
#[autumn_web::repository(Post, owner = org_id)]
pub trait PostRepository {}

let page = repo.list_scoped(7, &list_query, &page_req).await?;
```

To let visitors sort or filter by the column, remove the serde attribute, and
return a view type that does not have the column.

**Automation:** `manual` — the compiler does not name these sites. Search for
the hidden columns in `ListQuery::new` calls and in links with `sort=` or
`filter[`.

### Repositories: the list endpoint keeps a scope inside the tenant

**Why:** the generated `GET <api>` of a `tenant_scoped` repository with
`scope = ...` returned every row the scope's own query read. A scope that
shows all rows to an admin gave the admin of one tenant the rows of all
tenants.

**You are affected if** a repository has `api = ...`, `scope = ...` and
`tenant_scoped` or `soft_delete`:

- With `tenant_scoped`, the endpoint returns only the current tenant's rows. A
  request with no tenant gets a `500`, as from the other generated reads.
- With `tenant_scoped`, the model must have a `tenant_id` field. A model
  without one no longer compiles.
- With `soft_delete`, the endpoint no longer returns deleted rows.

If you want a list of every tenant's rows, for example for your own support
staff, write that handler yourself. `Post::scope(&ctx).load(&mut db)` returns
exactly what the scope returns.

For the same reason, check each hand-written handler that calls
`Post::scope(&ctx).load(..)`. The scope must add the tenant filter there
([authorization guide](../guide/authorization.md#scopes-on-a-tenant-scoped-or-soft-delete-repository)).

**Automation:** `manual` — only you know whether a list must cross tenants.

### Features: `webauthn` no longer turns on `webauthn-rs` features

**Why:** autumn-web never called `webauthn-rs`, but its `webauthn` feature
compiled it into every app that turned the feature on.

**You are affected if** you wrote your own `webauthn-rs` entry, it does not list
`danger-allow-state-serialisation`, and your code serializes ceremony state
(for example `PasskeyRegistration` in the session). Until now autumn-web turned
that feature on for you. Without it the build fails: the state types do not
implement `Serialize` and `Deserialize`. An app from
`autumn generate auth --passkeys` already lists the feature.

**Before (`{X.Y}`):**

```toml
webauthn-rs = "0.6"
```

**After (`{(X+1).0}`):**

```toml
webauthn-rs = { version = "0.6", features = ["danger-allow-state-serialisation"] }
```

**Automation:** `manual` — whether your code serializes ceremony state is not
visible from `Cargo.toml`.

### Routing: an `#[intercept]` argument that is not a path is an error

**Why:** `#[intercept]` takes one path to a layer. It dropped any other
argument without an error, so `#[intercept(ApiKeyLayer::new(KEY))]` compiled
and mounted no layer. If that layer refused requests, the route was open.

**You are affected if** your build stops at an `#[intercept]` with "takes one
path to a layer". The layer on that route has never run. If it was a guard,
check who has reached the route.

**Before:**

```rust
#[get("/partners")]
#[intercept(ApiKeyLayer::new("reports"))]
async fn partners() -> &'static str { "partners only" }
```

**After:** name the layer in a `const`.

```rust
const PARTNERS: ApiKeyLayer = ApiKeyLayer::new("reports");

#[get("/partners")]
#[intercept(PARTNERS)]
async fn partners() -> &'static str { "partners only" }
```

If the layer needs a value that is known only at run time, mount the route with
`AppBuilder::scoped`, which takes any layer. Write `#[intercept(A, B)]` as two
attributes. The first one is the outermost layer.

Test the route after the change: the layer now runs for the first time.

**Automation:** `manual`. The compiler reports each place.

### Caching: a page in a `scoped` group is stored under its full path

**Why:** `CacheResponseLayer` built its key from a URI without the group's
prefix. Two groups on one store answered with each other's pages.

**You are affected if** you mount `CacheResponseLayer` on a `scoped` group or a
nested router, and you do one of these:

- You call `invalidate` with the key of a page. The old key matches nothing
  now, and the stale page stays.
- You keep the pages in Redis. The entries under the old keys are not read
  again, and a `RedisCache` page has no time to live. Call `clear()` on that
  cache once, after the last replica on the old release stops.

A page that is not in a group keeps its key. If a layer in front of the cache
rewrites the URI, the key is now the request URI, a space and the rewritten
URI.

**Before (`{X.Y}`):**

```rust,ignore
// The page at /products/1.
pages.invalidate("http:/1");
```

**After (`{(X+1).0}`):**

```rust,ignore
pages.invalidate("http:/products/1");
```

**Automation:** `manual`. The key is a string, and the group's prefix is not
visible at the call.

### Templates: maud 0.28 renames `Markup` to `Html` and removes `PreEscaped`

**Why:** Autumn moves from maud 0.27 to 0.28. maud now has one type for HTML,
`Html`. Each call that skips escaping has a name that is easy to find in a
review. A template with no dynamic value is now a constant and allocates
nothing.

**You are affected if your app, plugin or UI crate depends on `maud`.** The
`html!` macro names the `maud` crate, so its version must match Autumn's. Set
it to `0.28` in the same change as `autumn-web`.

| Item | Before | After |
| --- | --- | --- |
| `Cargo.toml` | `maud = "0.27"` | `maud = "0.28"` |
| A handler or helper that returns HTML | `Markup` | `Html` |
| The doctype | `(PreEscaped("<!DOCTYPE html>"))` | `(maud::DOCTYPE)` |
| Trusted HTML in a constant | `PreEscaped(CSS)` | `Html::from_already_escaped_const(CSS)` |
| Trusted HTML in a `String` | `PreEscaped(html)` | `Html::from_already_escaped(html)` |
| The inner text | `markup.0` | `html.into_string()` |
| A type that renders itself | `impl Render`, `fn render_to(&self, &mut String)` | `impl ToHtml`, `fn append_html_to(&self, &mut Output)` |
| To render such a type | `value.render()` | `value.to_html()` |
| To escape into a buffer | `Escaper::new(&mut s)` | `Output::push(value)` |

This includes the `autumn_web::a11y` controls and `HtmxFragments`: they
implement `maud::ToHtml`, so `Button::new("Save").render()` is now
`Button::new("Save").to_html()`.

`autumn_web::Markup` and the prelude's `Markup` still work. They are the
deprecated alias from maud, so the compiler prints a warning for each use.

`autumn_web::Html` is the HTML of a template. It is not
`axum::response::Html`, which marks any body as HTML. The prelude now exports
the name `Html`. An explicit `use axum::response::Html` in your file still
wins over the prelude. If a file needs both, write one of them with its path.

**Before (`{X.Y}`):**

```rust,ignore
use autumn_web::prelude::*;

fn layout(content: Markup) -> Markup {
    html! { (PreEscaped("<!DOCTYPE html>")) html { body { (content) } } }
}

fn article(rendered: &str) -> Markup {
    html! { article { (PreEscaped(rendered)) } }
}
```

**After (`{(X+1).0}`):**

```rust,ignore
use autumn_web::prelude::*;

fn layout(content: Html) -> Html {
    html! { (maud::DOCTYPE) html { body { (content) } } }
}

fn article(rendered: &str) -> Html {
    html! { article { (Html::from_already_escaped(rendered.to_owned())) } }
}
```

**Automation:** `manual`. `autumn upgrade` renames function calls only, and
`Markup` is a type. The replacement for `PreEscaped` depends on its argument: a
constant or a `String`. The compiler names each site.

### Config: `LogConfig` has a `buffered` field

**Why:** The JSON log now collects lines while the server accepts requests, and
writes them together at most 5 ms later. `log.buffered` turns that off.

**You are affected if your code builds a `LogConfig` with a struct literal that
names every field.** Add the new field, or end the literal with
`..LogConfig::default()`. An app that sets `[log]` in `autumn.toml` changes
nothing.

**Before (`{X.Y}`):**

```rust,ignore
let log = LogConfig {
    level: "info".to_owned(),
    format: LogFormat::Json,
    filter_parameters: Vec::new(),
    unfilter_parameters: Vec::new(),
    access_log: true,
    access_log_exclude: Vec::new(),
    capture: LogCaptureConfig::default(),
};
```

**After (`{(X+1).0}`):**

```rust,ignore
let log = LogConfig {
    level: "info".to_owned(),
    format: LogFormat::Json,
    access_log_exclude: Vec::new(),
    ..LogConfig::default()
};
```

**A log shipper sees no difference:** the lines, their order and their bytes are
the same. A process that is killed or calls `std::process::exit` can lose the
`INFO` lines of its last 5 ms.
Set `log.buffered = false` if that matters more to you than throughput.

**Automation:** `manual`. The compiler names each site.

### {Area}: {Short description}

**Why:** One or two sentences on the motivation.

**Before (`{X.Y}`):**

```rust
// paste a minimal, compiling example from the old version
```

**After (`{(X+1).0}`):**

```rust
// paste the equivalent on the new version
```

**Automation:** `manual` — {why no codemod applies: it needs new arguments, it
is a configuration or behaviour change, it is only reachable inside a macro, ….
For a change `autumn upgrade` *does* rewrite, use `auto` (safe by construction:
renames and import moves) or `review` (rewritten, every site flagged for a
human) instead, and name the shipped codemod id from
`crates/autumn-cli/src/upgrade/migrations.rs` in this paragraph.}

Every breaking change carries this label — `scripts/check-migration-guides.sh`
fails without it, and fails an `auto`/`review` label that names no shipped
codemod, or a rename-level change left `manual` with no reason (issue #1629).

---

## Plugin authors

**Required whenever this release changes the declared stable plugin surface**
(`autumn_web::plugin_contract::PLUGIN_SURFACES`) — `scripts/check-plugin-surface.sh`
fails a surface change that leaves this section empty or unwritten. Delete the
section entirely when the plugin surface did not change.

Everything here is addressed to someone maintaining an `autumn-plugin-*` /
`autumn-*-plugin` crate, not to an application author. See
[`docs/plugins.md`](../plugins.md#the-plugin-api-contract) for the tiers.

- **Stable surface changed:** {the API, what changed, and the replacement — or
  "none". Every entry here is a `**Breaking:**` change in the changelog and
  needs its own section under *Breaking changes* above.}
- **Experimental surface changed:** {the API and what changed — or "none".
  Experimental surface may change in any release, so this is a courtesy, not a
  promise. Plugins that declared it with `uses_experimental` are the audience.}
- **New stable surface:** {additive APIs plugin authors can now rely on — or
  "none". These are not breaking; they are why a plugin author reads this
  section for the good news too.}
- **Declared range to move to:** each release, bump the literal in
  `Plugin::contract`'s `.autumn_web("…")` to the new series (or write it with
  `lockstep_range(env!("CARGO_PKG_VERSION"))` if the plugin releases in
  lockstep with the framework) and re-run
  `autumn plugin-check --plugin-name <your-plugin>`. The examples in the
  `Plugin::contract` and `plugin_contract` rustdoc now name `"0.12"`, the
  series 0.12.0 opened; copy the shape, not the literal.

## Compiler error cheat sheet

Paste the most common errors a user will hit and the fix. This is the
single most valuable section of the guide — keep it factual and short.

| Error message (truncated) | Where you see it | Fix |
|---------------------------|------------------|-----|
| `error[E0432]: unresolved import \`autumn_web::foo\`` | module reorganized | `use autumn_web::<new path>;` |
| `error[E0061]: this function takes 2 arguments but 1 was supplied` | `App::run` added a parameter | see [Breaking changes › {Area}] |
| ``error[E0308]: mismatched types`` (expected `&PasswordDigest`, found `&str`) | `verify_password` call | wrap with `PasswordDigest::new(..)` |
| ``field `password_digest` holds a secret `PasswordDigest` `` | `#[model]` field | add `#[private]` to the field |
| ``no method named `as_deref` found for enum `Option<UserId>` `` | `ctx.user_id.as_deref()` | `ctx.user_id.as_ref().map(UserId::as_str)` |
| ``expected `String`, found `PrincipalId` `` | `Current::actor()` or `AuditEvent::actor_id` read as a `String` | `.into_string()`, or keep the `PrincipalId` |
| ``expected `&SessionId`, found `&str` `` | a `SessionStore` method or `MemoryStore::save` call | `&id.into()`, or take `&SessionId` in your impl |
| ``expected `&JobId`, found `&String` `` | `JobAdminBackend::retry`, `discard` or `cancel` | pass the record's `id`, or `&JobId::new(id)` |
| ``method `customer_by_id` has an incompatible type for trait`` | a custom `BillingStore` | take `&CustomerId` (and the other typed ids), see [Breaking changes › Billing] |
| ``cannot find function, tuple struct or tuple variant `PreEscaped` `` | a template with raw HTML | `Html::from_already_escaped(..)`, or `maud::DOCTYPE`, see [Breaking changes › Templates](#templates-maud-028-renames-markup-to-html-and-removes-preescaped) |
| ``no method named `render` found for struct `Button` `` | an `autumn_web::a11y` control | `use maud::ToHtml;` and `.to_html()` |
| ``expected `Html`, found `PreEscaped<String>` `` | `Cargo.toml` still names `maud = "0.27"` | `maud = "0.28"` |

## Configuration changes

- `autumn.toml` keys that were renamed, removed, or have new defaults.
- New `AUTUMN_*` environment variables.
- Default profile changes.

If nothing changed, delete this section.

## Behavior changes

Changes that still compile but behave differently at runtime. Examples:

- Error responses adopted a new JSON shape.
- A default middleware is now ordered differently.
- A scheduled task now runs on a different worker.

If nothing changed, delete this section.

## Deprecations retained from `{X.Y}`

Items that were deprecated during the `{X.Y}` line and have now been
removed. Link each to the release where the deprecation notice first
appeared so users can see how much warning they had.

### Config-key removals

Config keys removed in this major release were registered in
`DEPRECATED_CONFIG_KEYS` (`crates/autumn-web/src/config.rs`) with `remove_in = "{X+1}.0.0"`.
Startup issued a `WARN` log entry for each deprecated key detected in the config
(via `since = "{X.Y}"`), and `autumn doctor` surfaced them in the
`deprecated_keys` check.

For each removed config key, fill in the table below:

| Removed key (TOML / env var) | Replacement | Deprecated since | References |
|------------------------------|-------------|------------------|------------|
| `section.old_key` / `AUTUMN_SECTION__OLD_KEY` | `section.new_key` | `{X.Y}.0` | (link to changelog) |

If no config keys were removed, delete this subsection.

## Upstream dependency updates

For each major dependency bump carried with this release:

- Link to that project's upstream migration notes.
- Call out any of their changes that leak through Autumn's public API.

If no majors were carried, delete this section.

## How to verify

The reader's proof the upgrade landed. Keep it to concrete, checkable steps —
commands with expected output, not "make sure everything works". Required by
`scripts/check-migration-guides.sh`.

1. `cargo check` — clean, with none of the errors in the cheat sheet above.
2. `cargo test` — the suite is green on the new version.
3. `autumn doctor --strict` — no findings.
4. {one step per breaking change: the observable behaviour that proves the fix
   was applied, e.g. "hit `/x` and confirm the response carries `Y`"}

### Guide-only upgrade walkthrough

(The heading keeps its historical name; the walk-through itself is
codemod-first.) Upgrade an app scaffolded with `autumn new` on the **previous** release
**codemod-first** — `autumn upgrade` before any manual step — using only this
guide for what remains, and record the result here before publishing to
crates.io. See [`docs/release-checklist.md`](../release-checklist.md),
*Migration Guide Gate*.

- **Codemod:** {the `autumn upgrade` invocation the walk-through ran first, and
  what it covered. Required once this release ships any `auto`/`review`
  codemod; the remaining manual steps below must be only the `review`/`manual`
  changes.}
- **Status:** pending
  {the value must *begin* with `performed YYYY-MM-DD` once the walk-through is
  done, or `backfilled` for a guide written after its release shipped;
  `pending` is accepted only while this file is still `next.md`}
- **From → to:** `autumn-cli {X.Y.Z}` app upgraded to `autumn-web {X.Z.0}`
- **Elapsed:** {minutes — the budget is under 30 for a guide-only
  walk-through, and under 10 once `autumn upgrade` covers this release's
  rename-level changes (issue #1629)}
- **Gaps found and fixed in this guide:** {none, or what the walk-through
  exposed}

## Troubleshooting

Known rough edges, workarounds, and known-good version combinations
(e.g. "use `diesel 2.2.5+` — earlier `2.2.x` releases have a known
`pq-sys` linkage issue on macOS").

## Reporting problems

If you hit something not covered here, please open an issue at
<https://github.com/autumn-foundation/autumn/issues> with:

- The error message or unexpected behavior.
- The old version you upgraded from.
- A minimal reproduction if possible.

Migration guides are living documents — we update them based on user
reports for the first few months after a major release.
