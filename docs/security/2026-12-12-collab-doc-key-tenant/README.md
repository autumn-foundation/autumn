# 2026-12-12: Two tenants with the same record id shared one live collaborative document

## Surface

`autumn_web::collab::hub::doc_key` and `CollabHub::open_with`, for every
`#[ws]` handler that serves a `#[collaborative]` field the way
`docs/guide/collaboration.md` ("Serve a live session") shows.

## Threat model

Against an app that enables `[tenancy]`, keeps each tenant's rows on its own
shard or SQLite file (`docs/guide/sharding.md`, `docs/guide/sqlite-fleet.md`:
ids are shard-local `BIGSERIAL`, so every tenant has a note 1), and serves a
collaborative field as the guide shows, a signed-in member of tenant B who
opens tenant B's own note 1 while someone in tenant A is editing tenant A's
note 1 reads tenant A's live text and edits it. When the last editor leaves,
the guide's persist-on-leave loop writes the shared text into whichever row
that handler loaded. The app author authorized the record and used the
framework's key helper, which is all the guide asks.

## Problem

`doc_key(table, pk, column)` returned `{table}:{pk}:{column}`. The hub keeps
one live document per key, and the channel and presence topics come from the
same key. Nothing put the tenant in it. Its siblings do:
`Notifications::topic` is `notifications:{tenant}:{recipient}` inside a tenant
scope, and a `tenant_scoped` repository broadcasts on `tenant:{id}:{table}`.

Apps with row-level tenancy on one shared table are not affected: one id
sequence gives every row its own id.

## Reproduction

`crates/autumn-web/tests/integration/collab_tenant_scope.rs`: subdomain
tenancy, a per-tenant note store where both tenants own note 1, the guide's
handler, two real WebSocket clients.

```
cargo test -p autumn-web --features "test-support,collab,presence" \
  --test integration_tests collab_tenant_scope
```

`trunk-failure.txt` is the red run on trunk-dev 7876bed (tenant B's snapshot
is tenant A's sentinel). With the read assertion removed, tenant B's insert
arrived at tenant A's socket as an `ops` frame. `after.txt` is the green run.
Both were run from a binary holding only this module, because the
consolidated binary needs more memory than the machine had.

## Fix

Inside a tenant scope `doc_key` returns `tenant:{tenant}:{table}:{pk}:{column}`.
Outside one it is unchanged. The guide now says the key must name one record
across every tenant, and that the key for `hub.close` must be built in the
handler (inside the scope) and moved into the socket closure, which runs on
its own task. `examples/collab-notes` already does that.

The hub itself still takes any string. A key an app builds by hand must carry
the tenant itself; the guide says so.

## Variants checked

- Channel and presence topics: derived from the key by `topic_for`, fixed
  with it.
- `CollabResolver` (offline merge): keyed by field name, not by document key;
  the sync server scopes every statement by tenant.
- `Notifications::topic`, repository broadcast topics: already tenant-scoped.

## Affected versions

0.8.0 (first release with the hub) through 0.12.0.
