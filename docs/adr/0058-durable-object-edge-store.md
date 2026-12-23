# ADR 0058: A Durable Object Store per Tenant for the Edge Lane on Cloudflare

- Status: Accepted
- Date: 2026-12-09
- Deciders: Autumn maintainers
- Tags: edge, cloudflare, durable-objects, sqlite, tenancy
- Amends: [ADR-0011](0011-edge-capsule-read-lane.md) (Non-Goal "automatic
  data replication into the edge KV"),
  [ADR-0024](0024-web-standard-js-edge-host.md)

## Context

The edge lane reads data through one seam, `EdgeKv::get`. On Cloudflare,
`autumn edge bundle` binds it to a Workers KV namespace (`EDGE_KV`). The
guide says "the origin publishes into the namespace". No code does this.
`CacheEdgeKv` publishes into the origin's own cache. Nothing moves a byte
from the origin to Cloudflare, so each app writes its own publisher against
the Cloudflare API.

Workers KV has three more costs for this lane:

1. **Slow, unordered propagation.** A write can take 60 s or more to reach
   every location. Two keys written together can arrive apart.
2. **Async reads.** A WASI call is synchronous, so the JS host replays the
   capsule once per new key (ADR-0024).
3. **One namespace for every tenant.** A per-tenant key prefix is a
   convention, not isolation.

The SQLite fleet (ADR-0019) already gives each tenant its own database at
the origin (`[database.fleet] mode = "tenant"`). Cloudflare Durable Objects
with SQLite storage (GA 2025-04-07) are the same shape at the edge: one
SQLite database per named object.

| Fact | Value |
| --- | --- |
| Read API | `ctx.storage.sql.exec(...)`. It is **synchronous**. |
| Atomic write | `ctx.storage.transactionSync(fn)` |
| Storage | 10 GB per object, no account cap on Workers Paid |
| Value or row | 8 MB at most |
| Throughput | soft limit 1,000 requests/s per object |
| Recovery | point-in-time restore, 30 days |
| Price (Paid) | rows read: 25 bn/month included, then $0.001/M. Rows written: 50 M/month included, then $1.00/M. Storage: 5 GB-month included, then $0.20/GB-month. |
| Location | an object lives in one data centre, near its first caller. It does not replicate for reads. |

The last row is the main limit. One object is not a global read cache. Per
tenant, it is a good fit: a tenant's users are usually near each other, and
the object is created near the first of them.

`autumn-plugin-cloudflare` is a separate crate. It runs at the **origin**,
on tokio, behind Cloudflare. It cannot run inside a Worker. It already
sends requests to Cloudflare: its cache purge client.

## Decision

Add a Durable Object store, one object per tenant, as a second Cloudflare
substrate for `EdgeKv`, and add the missing origin publisher. The edge stays
read-only.

```mermaid
flowchart LR
  subgraph origin["Origin (autumn-web + autumn-plugin-cloudflare)"]
    P["EdgePublisher::publish(tenant, version, entries)"]
  end
  subgraph worker["Worker (autumn edge bundle --store durable-object)"]
    W["worker.mjs"] --> G["EdgeGateway"]
    G -- "kvFor(request): shard = subdomain" --> D
    W -- "POST /__autumn/edge/publish<br/>(HMAC-signed)" --> D["AutumnEdgeStore DO per tenant<br/>(SQLite: key, value, version)"]
  end
  P -- "HTTPS" --> W
  R["request"] --> W
```

1. **The store.** `autumn-edge-host.mjs` exports `EdgeStore`, the store over
   a Durable Object's `ctx.storage`. It has one table,
   `edge_kv(key, value, version)`, and two methods:
   - `read(key)`: the value, or `null`.
   - `publish({ version, entries })`: writes every entry in one
     `transactionSync`. An entry older than the stored one is skipped, so a
     late publish cannot undo a newer one. An equal version writes again, so
     a retry is harmless. A `null` value is a tombstone: it deletes the key
     and keeps its version.
   The host module still imports no vendor module. The generated
   `worker.mjs` wraps `EdgeStore` in a `DurableObject` class,
   `AutumnEdgeStore`, and calls it over RPC.
2. **One object per tenant.** The shard of a request is its tenant, read
   from the subdomain as `tenancy.source = "subdomain"` reads it at the
   origin (`--base-domain` is `tenancy.base_domain`). A shard name follows
   the fleet's tenant id rule: `[a-z0-9_-]`, at most 128 bytes, starting
   with a letter or a digit. A request with no valid tenant has no `kv`
   capability, so a `needs(kv)` route falls through to the origin.
   `--shard single` uses one object, `default`, for an app with no tenants.
   A custom Worker passes its own `kvFor(request)` to `createEdgeGateway`.
   The header tenancy source is not offered: at the edge, the client sets
   every header.
3. **The capsule still only reads.** `EdgeKv` keeps one method. A failed
   read is a miss. ADR-0011's rules hold: reads only, a miss is legal,
   never authoritative.
4. **The publish route.** The Worker answers `POST /__autumn/edge/publish`.
   The body is `{ shard, version, entries: [{ key, value_b64 }] }`. The
   request carries `x-autumn-edge-timestamp` (unix seconds) and
   `x-autumn-edge-signature: v1=<hex>`, the HMAC-SHA256 of
   `<timestamp>.<body>` under the Worker secret `EDGE_PUBLISH_SECRET`. The
   Worker refuses a timestamp more than 300 s from its clock, a bad
   signature, a body over 32 MiB, more than 1,000 entries, a key over
   512 bytes, and a value over 7 MiB (Cloudflare caps a SQLite row at
   8 MB). With no secret set, it refuses every publish. A replay inside
   the window changes nothing, because of the version rule.
5. **`autumn edge bundle --store durable-object`** writes the binding and a
   `new_sqlite_classes` migration into a new `wrangler.toml`, and the store
   class and publish route into `worker.mjs`. `--store kv` stays the
   default. Autumn calls no Cloudflare API.
6. **The publisher is in `autumn-plugin-cloudflare`.** `EdgePublisher` signs
   and posts a batch. It retries a 503 and a network error. The plugin
   already has an HTTP client and a secret, so this adds no dependency.
7. **No `workers-rs`.** A capsule is `wasm32-wasip1`. `workers-rs` needs
   `wasm32-unknown-unknown` and `wasm-bindgen`. ADR-0011 and ADR-0024
   refuse a vendor binding.
8. **Tests.** `js/test/store.test.mjs` runs `EdgeStore` on `node:sqlite`,
   the publish route, the signature, the shard rule and `kvFor`. Fixed
   signature vectors are in both this suite and the plugin's tests.

## Consequences

### Positive

- The guide's claim "the origin publishes" is true on Cloudflare.
- Each tenant's edge data is its own database, as at the origin.
- A publish is atomic and ordered. A reader near the object sees it at once.
- Publish has a defined contract, held by shared test vectors.

### Negative

- **Single location per tenant.** A read from far away is slower than
  Workers KV. Use `kv` for global, read-mostly data.
- **Cost per read.** Each `kv_get` is one Durable Object request and one row
  read. Workers KV reads are cheaper at high volume.
- **A write route on the Worker.** The route is a new attack surface. It
  accepts only signed, fresh bodies, and it writes only the store.
- **Two repos share a contract.** The signature format lives in
  `autumn-edge` and `autumn-plugin-cloudflare`. Shared vectors hold it.
- **Node 22.5+** for the JS host suite (`node:sqlite`). CI uses Node 22.

## Alternatives Considered

1. **A publisher for Workers KV only.** It fixes the missing publisher, but
   not order, replay or tenant isolation.
2. **D1.** D1 is SQLite on Durable Objects, with global read replicas
   (beta). Its Worker API is async, so replay stays, and it is one database,
   not one per tenant. Revisit when read replicas are GA.
3. **A `needs(sql)` capability.** A capsule runs named, read-only queries.
   Much larger: a new wire op, a SQL engine in the reference host, and
   conformance for result bytes. Needs its own ADR.
4. **Edge writes into the object.** Refused. ADR-0011: the origin is the
   authority for every write.
5. **Put all of this in `autumn-plugin-cloudflare`.** The plugin runs at the
   origin. The Worker half ships in the tested JS host and the bundle.

## Follow-On Work

1. Run the capsule inside the tenant's object. The object reads
   `ctx.storage.sql` synchronously, so `Capsule.runSync` needs no replay.
2. Publish on `CacheEdgeKv` writes, behind an opt-in.
3. Revisit D1 read replicas and the `needs(sql)` capability.
4. Edge identity from the store. See the next section.

## Follow-On: Edge Identity From the Store

ADR-0005 keeps authentication at the host. The host checks the session
cookie, asks an authoritative store if the session is live, and gives the
capsule only `EdgeIdentity`. ADR-0005 also says that the store must give
read-after-write, so that a sign-out takes effect at once. Workers KV does
not give that. A Durable Object does: each object runs its reads and
writes in order. So the tenant's object can be the session store for
`needs(identity)` routes.

Sign-in, sign-up and password changes stay at the origin. The edge only
reads.

### Records

The origin publishes one record for each live session, in the tenant's
object, with the publish contract above:

| Key | Value |
|---|---|
| `session:<hex SHA-256 of the session id>` | `{"user_id", "roles", "expires_at"}` (JSON, unix seconds) |

- The key holds a hash, not the session id. A copy of the store does not
  give a credential that works.
- The value holds only the claims that `EdgeIdentity` carries. No email,
  no name, no other session data.
- The version is the session's write counter. A sign-out publishes `null`
  for the key.

### Worker

`autumn edge bundle --identity session` passes the host's
`sessionIdentity` resolver to `createEdgeGateway`:

1. Read the session cookie (`--session-cookie`, default `autumn.sid`).
   Take the id, the part before the `.` of `<id>.<hmac hex>`.
2. Read `session:<hex SHA-256 of the id>` from the request's shard.
3. Give `{user_id, roles}` when the record parses and `expires_at` is in
   the future. Else give `null`.

The Worker does not check the cookie's HMAC, so it holds no signing key.
The record is the authority: the origin publishes one only for a session
that it signed, and a session id is a random UUID, so a forged id finds no
record. A Worker that held the signing key could sign a session cookie,
CSRF token or any other value that the key signs, for every tenant. The
check would add nothing that the record does not already give.

The capsule never sees the cookie, the id or the record. Its `needs(kv)`
reads miss every `session:` key.

A bad cookie, a missing record or an expired record is an unauthenticated
miss. A store failure throws. In both cases a `needs(identity)` route falls
through to the origin (ADR-0005).

### Sign-Out

The origin sends the tombstone before it answers the sign-out request. If
the publish fails, the origin answers with an error and the session stays
live at the origin too. So the origin and the edge do not disagree. A short
`expires_at` (shorter than the cookie's max age) limits the time a lost
tombstone can matter.

### Revocation

Session tracking from `autumn generate auth` revokes a session with a delete
of its tracked row. The session store sees no save and no destroy, and the
row has only the SHA-256 of the id. A client that uses only edge routes never
reaches `require_tracked_session`. Without more, its record stays live until
`expires_at`.

So `SessionStore` has a third way to end a session: `revoke_digests`. The
tracked digest is also the hash in the record key, so a publisher can write
the tombstone from it. The generated code deletes with
`RETURNING token_digest` and calls `autumn_web::session::revoke_digests` in the
same transaction. If a tombstone fails, the revocation rolls back and the
user gets an error, as for a sign-out. The default method does nothing, so an
app with no edge store pays only for the `RETURNING`.

The transaction stays open during the publish. A store must set a short time
limit. The alternative, a publish after the commit, cannot be tried again:
the rows with the digests are gone.

### Work

- Done: the `autumn-edge` JS host exports `sessionIdentity`,
  `sessionCookieId`, `sessionKey` and `durableObjectSessions`.
  `autumn edge bundle` has `--identity session` and `--session-cookie`,
  and both need `--store durable-object`. Node tests run the resolver on
  `node:sqlite` from the cookie to the capsule's request frame, with a
  sign-out tombstone.
- Next: a workerd CI step, once `examples/edge-greeting` has a
  `needs(identity)` route. That route needs an origin identity provider
  too, for the conformance suite.
- Done: the origin publishes the records. `autumn-plugin-cloudflare`
  wraps the app's `SessionStore` in `EdgeSessionStore` (its ADR 0003). A
  save with a user publishes the record. A save without one, and a destroy,
  publish a tombstone. A failed tombstone fails the sign-out. The session
  layer runs outside tenancy, so the store reads the tenant from session
  data.
- Done: revocation reaches the store too (#3970). See "Revocation".
