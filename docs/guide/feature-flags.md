# Feature Flags

Feature flags let you ship code in a disabled state and then activate it for
specific users, groups, or percentage rollouts — **without a redeploy**.  The
flag store is pluggable so you can start with an in-memory store during
development, switch to Postgres in production, and keep a consistent API
throughout.

---

## Quick start

### 1. Register the flag store

```rust
use autumn_web::feature_flags::InMemoryFlagStore;

autumn_web::app()
    .with_flag_store(InMemoryFlagStore::new())
    .routes(routes![dashboard])
    .run()
    .await;
```

In production, replace `InMemoryFlagStore` with the Postgres-backed store so
that flags survive restarts and propagate across replicas:

```rust
use autumn_web::feature_flags::{InMemoryFlagStore, FlagStore, pg::PgFlagStore};
use std::sync::Arc;
use std::time::Duration;

// `from_database_config` yields `None` unless the configured primary names
// Postgres — this store opens a `PgConnection` and notifies through
// `pg_notify`, so it cannot serve a `sqlite://` target.
let store: Arc<dyn FlagStore> = match PgFlagStore::from_database_config(&config.database) {
    Some(store) => {
        let store = Arc::new(store);
        // Refresh all flags now and then each second, off the request path.
        PgFlagStore::spawn_poll_listener(Arc::clone(&store), Duration::from_secs(1));
        store
    }
    None => Arc::new(InMemoryFlagStore::new()),
};

autumn_web::app()
    .with_flag_store(store)
    .run()
    .await;
```

Run the bundled migration to create the `autumn_feature_flags` and
`feature_flag_changes` tables:

```sh
autumn migrate
```

### 2. Gate a handler

The `Flags` extractor resolves the current actor from the session and exposes
a `flags.enabled(key)` method:

```rust
use autumn_web::prelude::*;
use autumn_web::feature_flags::Flags;

#[get("/dashboard")]
async fn dashboard(flags: Flags) -> Markup {
    html! {
        @if flags.enabled("beta_inbox") {
            (render_beta_inbox())
        } @else {
            (render_classic_inbox())
        }
    }
}
```

### 3. Gate a whole handler with the macro

The `#[feature_flag]` attribute macro returns 404 when the flag is disabled
and the actor is not in any allow-list:

```rust
use autumn_web::prelude::*;

#[get("/new-dashboard")]
#[feature_flag("beta_dashboard")]
async fn new_dashboard() -> &'static str {
    "New dashboard"
}
```

Supply a custom fallback handler for a nicer response:

```rust
#[get("/new-dashboard")]
#[feature_flag("beta_dashboard", fallback = upgrade_prompt)]
async fn new_dashboard() -> &'static str {
    "New dashboard"
}

async fn upgrade_prompt() -> impl IntoResponse {
    (StatusCode::FORBIDDEN, "This feature is not yet enabled for your account.")
}
```

---

## Evaluation order

For a given `(flag, actor)` pair, rules are checked in this order:

| Priority | Rule                   | Result when…                                                                       |
|----------|------------------------|------------------------------------------------------------------------------------|
| 1        | **Kill switch**        | `enabled = false` → **always off** (overrides all other rules)                     |
| 2        | **Global on**          | `enabled = true` AND `rollout_pct >= 100` → **always on** for every actor          |
| 3        | **Actor allowlist**    | `enabled = true` AND the actor's ID is in `actor_allowlist` → on for that actor    |
| 4        | **Group allowlist**    | `enabled = true` AND the actor belongs to a group in `group_allowlist` → on        |
| 5        | **Percent rollout**    | `enabled = true` AND actor's deterministic bucket < `rollout_pct` → on             |
| 6        | **Default**            | Returns `false` (fail-closed). An unknown flag gets its declared default.          |

A flag that the store does not hold gets its declared default
(`FeatureFlagService::with_default`), or `false`.

> **Note:** `enabled = true` alone does **not** enable a flag for all actors — it
> only means the kill switch is off.  To enable for everyone set `rollout_pct = 100`
> (e.g. `autumn flags enable <key>` which sets both `enabled = true` and
> `rollout_pct = 100`).  Setting `enabled = false` is an instant kill switch that
> overrides rollout percentages and all allowlists.

---

## Kill switches

A flag with `enabled = false` and no allow-lists acts as a kill switch: it is
off for every actor regardless of rollout percentage.  You can disable any
feature instantly at the CLI:

```sh
autumn flags disable dark_mode
```

This writes to the database. Each replica reads all flags again on its next
refresh, so the change reaches every replica in about one poll interval
(1 second in the example above). Autumn does not `LISTEN` on a channel. The
store also sends `NOTIFY autumn_flags` for other tools.

---

## Store failures

`PgFlagStore` keeps all flags in memory. A flag read does not connect to the
database on the request thread. When the snapshot is older than the TTL
(default 1 second), the store refreshes it on Tokio's blocking pool and
returns the current value at once. `spawn_poll_listener` refreshes on its own
thread.

When the database fails, flags do not change:

1. A failed refresh keeps the last-known snapshot. The store logs a warning
   and counts the error (`PgFlagStore::refresh_errors`).
2. A failed read in `FeatureFlagService` uses the last-known value for that
   flag. The service logs a warning and counts the error
   (`FeatureFlagService::store_errors`).
3. With no last-known value, the flag gets its declared default:

```rust
let service = FeatureFlagService::new(store)
    // Stay on if the store cannot answer at startup.
    .with_default("checkout_v2", true);

autumn_web::app()
    .with_flag_service(service)
    .run()
    .await;
```

When the app installs the flag service, it calls `FlagStore::preload` once and
waits up to 10 seconds for it. This occurs in every mode (server, `autumn
build`, one-off tasks, replay), before later state initializers, job workers,
startup hooks and requests. If the load takes longer, the app continues and
reads get declared defaults until the load ends. Outside an app, call
`PgFlagStore::refresh` to load the flags.

Each store connection has a 5 second statement timeout. The store adds a 5
second `connect_timeout` when the URL sets none. While refreshes fail, the wait
between attempts doubles, up to 30 seconds.

---

## Percent rollouts

Percent-rollout buckets are computed with a FNV-1a hash over the UTF-8
encoding of `"<flag_name>:<actor_id>"` modulo 100.  This means:

- **Stable**: the same actor always lands in the same bucket across restarts.
- **Independent**: changing `rollout_pct` only shifts the cohort boundary, it
  does not reassign any existing actor's bucket.
- **No external dependency**: the hash is computed in-process without a
  third-party library.

```sh
autumn flags set-rollout dark_mode 25   # enable for 25% of actors
autumn flags set-rollout dark_mode 100  # roll out to everyone
```

---

## Actor allowlists

Add individual actors to the allowlist for early-access testing:

```sh
autumn flags allow dark_mode user:42
```

Allowlists are evaluated before the percent rollout, so allowlisted actors
always see the feature even if their bucket is above the rollout threshold.

---

## Group allowlists

Register a group resolver at startup to enable named-group gates:

```rust
use autumn_web::feature_flags::{FeatureFlagService, GroupResolver, InMemoryFlagStore};
use std::sync::Arc;

let store = Arc::new(InMemoryFlagStore::new());
let service = FeatureFlagService::new(store)
    .with_group_resolver(Arc::new(|actor_id, group| {
        // Return true when actor_id is a member of group.
        is_in_group(actor_id, group)
    }));
```

Then add groups to a flag:

```rust
service.add_group("beta_feature", "beta_testers", Some("cli")).unwrap();
```

---

## CLI reference

```
autumn flags list                       # list all flags with their current state
autumn flags enable <key>               # globally enable a flag (all actors)
autumn flags disable <key>              # globally disable a flag
autumn flags set-rollout <key> <pct>    # enable for pct% of actors (0–100)
autumn flags allow <key> <actor_id>     # add actor_id to the explicit allowlist
autumn flags audit                      # compare the flags the code reads with the store
```

---

## Clean up old flags

A flag the store does not hold is off, so a misspelt key hides a feature
without an error. A flag that has been on for everyone for months is a check
you can delete. `autumn flags audit` finds both. It reads your Rust source and
the Postgres flag store, and changes neither:

```sh
autumn flags audit
```

```text
4 flags in the store, 4 read by the code (38 files).

Read by the code, but not in the store, so off for everyone unless a default is declared:
  chekout_v2  src/routes/cart.rs:41  did you mean checkout_v2?
  Fix the key, or create the flag: `autumn flags disable <key>` adds it switched off.

Not changed for 30 days or more:
  dark_mode  on for everyone for 94 days  src/layout.rs:12 (+2 more): keep the new code, delete the check
  A flag that is meant to stay, such as a kill switch: `--ignore <key>`.

In the store, but no read found in the code:
  checkout_v2  off for everyone
```

| Option | Effect |
|---|---|
| `--path <DIR>` | Where the source is (default: this directory). Repeat it for crates that live elsewhere. |
| `--stale-days <N>` | How long a flag stays unchanged before it is listed (default 30). |
| `--ignore <KEY>` | Leave out a flag that is meant to stay, such as a kill switch. Repeat it. |
| `--strict` | Exit 2 on any finding. |

The command exits 2 when the code reads a flag that the store does not hold
and that has no declared default (`with_default`). A new flag is in that state
until you create it, so create it before you deploy the code. Other findings
do not change the exit code unless you pass `--strict`.

It finds `flags.enabled("key")` (also inside `html!`),
`service.is_enabled("key", actor)` and `#[feature_flag("key")]`, with the key
as a string or a constant. It does not count test code. It cannot know a key
that is worked out at run time: it counts those reads, and then does not fail
`--strict` for a flag with no read. A dependency outside `--path` can read a
flag too, so check before you delete one. The [admin panel](#admin-ui) can
delete a flag from the store.

---

## Admin UI

Register `FeatureFlagAdminModel` with the admin plugin for a web-based flag
management panel:

```rust
use autumn_admin_plugin::{AdminPlugin, prelude::*};
use autumn_admin_plugin::feature_flags::FeatureFlagAdminModel;

autumn_web::app()
    .plugin(
        AdminPlugin::new()
            .register(FeatureFlagAdminModel::default()),
    )
    .run()
    .await;
```

The panel is mounted at `/admin/feature-flags/` and provides:

- **List view**: key, enabled status, rollout %, actor allowlist
- **Edit view**: toggle enabled, set rollout %, manage allowlists
- **History tab**: per-flag audit trail from `feature_flag_changes`

---

## Testing

Use `InMemoryFlagStore` and `TestApp::with_flag_store` to control flags in
tests without touching a database:

```rust
use autumn_web::feature_flags::InMemoryFlagStore;
use autumn_web::test::TestApp;
use std::sync::Arc;

#[tokio::test]
async fn beta_inbox_is_hidden_by_default() {
    let client = TestApp::new()
        .with_flag_store(InMemoryFlagStore::new())
        .routes(routes![dashboard])
        .build();

    client.get("/dashboard").send().await.assert_ok();
    // beta inbox is NOT present when flag is off
}

#[tokio::test]
async fn beta_inbox_renders_when_flag_enabled() {
    let store = InMemoryFlagStore::new();
    store.enable("beta_inbox", None).unwrap();

    let client = TestApp::new()
        .with_flag_store(store)
        .routes(routes![dashboard])
        .build();

    client
        .get("/dashboard")
        .send()
        .await
        .assert_ok()
        .assert_body_contains("beta-inbox");
}
```

---

## Pluggable `FlagStore`

Implement `FlagStore` to back flags with any storage system (Redis, etcd,
LaunchDarkly SDK, etc.):

```rust
use autumn_web::feature_flags::{
    FlagChangeRecord, FlagConfig, FlagStore, FlagStoreError,
};

struct MyFlagStore { /* ... */ }

impl FlagStore for MyFlagStore {
    fn get(&self, key: &str) -> Result<Option<FlagConfig>, FlagStoreError> {
        // ...
    }
    // implement the remaining methods
}

autumn_web::app()
    .with_flag_store(MyFlagStore { /* ... */ })
    .run()
    .await;
```
