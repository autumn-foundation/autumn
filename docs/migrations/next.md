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

### Fleet: `DatabaseFleetConfig` has `replica_key`

**Why:** an app can set the replica key of each fleet database, to keep the
key of a replica it shipped before it moved to the fleet. See
[Replica keys](../guide/sqlite-fleet.md#replica-keys). The default `None`
keeps the default layout.

**You are affected only if your code builds a `DatabaseFleetConfig` with a
struct literal and no `..` spread.** TOML and `AUTUMN_*` config need no
change.

**Before (`{X.Y}`):**

```rust,ignore
DatabaseFleetConfig {
    mode: FleetMode::Tenant,
    root: "/var/lib/app/fleet".to_owned(),
    // ...every other field...
    replication_workers: 4,
}
```

**After (`{(X+1).0}`):**

```rust,ignore
DatabaseFleetConfig {
    mode: FleetMode::Tenant,
    root: "/var/lib/app/fleet".to_owned(),
    // ...every other field...
    replication_workers: 4,
    replica_key: None,
}
```

**Automation:** `manual` — `None` keeps the old keys, but a codemod cannot
know if the app wants a template.

### TLS: `TlsConfig` has `key_exchange`

**Why:** a listener can refuse clients with no post-quantum key exchange
(#3881). See [Post-quantum key exchange](../guide/tls.md#post-quantum-key-exchange).
The default `KeyExchange::Hybrid` keeps today's behavior: post-quantum groups
first, classical groups as fallback.

**You are affected only if your code builds a `TlsConfig` with a struct
literal and no `..` spread.** TOML and `AUTUMN_*` config need no change.

**Before (`{X.Y}`):**

```rust,ignore
TlsConfig {
    cert_path: Some("cert.pem".into()),
    key_path: Some("key.pem".into()),
    // ...every other field...
    client_auth: None,
}
```

**After (`{(X+1).0}`):**

```rust,ignore
TlsConfig {
    cert_path: Some("cert.pem".into()),
    key_path: Some("key.pem".into()),
    // ...every other field...
    client_auth: None,
    key_exchange: KeyExchange::Hybrid,
}
```

**Automation:** `manual` — one new field; a codemod cannot tell a literal from a `..` spread it should leave alone.

### Jobs: `record_deduplicated` takes a `WaitingMark`

**Why:** two adjacent `bool`s were easy to swap. The enum names the waiting
mark that the coalesced enqueue pushed.

**You are affected only if your code calls
`JobRegistry::record_deduplicated`** (a custom job backend).

**Before (`{X.Y}`):**

```rust,ignore
registry.record_deduplicated("send_email", true, false);
```

**After (`{(X+1).0}`):**

```rust,ignore
use autumn_web::actuator::WaitingMark;
registry.record_deduplicated("send_email", WaitingMark::Ready);
// `WaitingMark::pushed(was_scheduled)` maps the old flag.
```

**Automation:** `manual` — `(false, _)` is `WaitingMark::None`, `(true, false)`
is `Ready`, `(true, true)` is `Scheduled`.

### Capsule: `observed_db_roles` takes the `AppState`

**Why:** the function read two `bool`s that every caller took from the same
`AppState`.

**You are affected only if your code calls `capsule::observed_db_roles`.**
It is now built only with the `db` feature and without `sqlite`.

**Before (`{X.Y}`):**

```rust,ignore
let roles = observed_db_roles(state.pool().is_some(), state.replica_pool().is_some());
```

**After (`{(X+1).0}`):**

```rust,ignore
let roles = observed_db_roles(&state);
```

**Automation:** `manual`.

### Agent authority: `webmcp_exposure` takes `WebMcpFlags`

**Why:** three adjacent `bool`s were easy to swap.

**You are affected only if your code calls
`agent_authority::manifest::webmcp_exposure`.**

**Before (`{X.Y}`):**

```rust,ignore
webmcp_exposure(&input, tool, exclude, expose_all)
```

**After (`{(X+1).0}`):**

```rust,ignore
use autumn_web::agent_authority::manifest::WebMcpFlags;
webmcp_exposure(&input, WebMcpFlags { tool, exclude, expose_all })
```

**Automation:** `manual`.

### Security: `extract_client_ip` is removed

**Why:** it was deprecated in 0.9.0 for removal in the next breaking release.
Nothing in the framework used it.

**You are affected only if your code calls
`security::proxy::extract_client_ip`.**

**Before (`{X.Y}`):**

```rust,ignore
let ip = extract_client_ip(&req, true, &proxies, true);
```

**After (`{(X+1).0}`):**

```rust,ignore
// `resolver` is the app's `autumn_web::security::ProxyResolver`.
let ip = resolver.resolve_client_addr(&req);
```

**Automation:** `manual`.

### Tenancy: tenant ids are `TenantId`, not `String`

**Why:** a tenant id was a `String` in five shapes, so a call that swapped
it with another string compiled. `autumn_web::tenancy::TenantId` is a
newtype over `String`. It serializes as a plain string and maps to a `Text`
column, so no payload and no column changes. See
[ADR 0057](../adr/0057-typed-tenant-id.md).

**You are affected if your code reads the `Tenant` extractor's field, or
the result of `extract_tenant_from_parts` /
`extract_tenant_from_parts_with_domains`, as a `String`.** `with_tenant`
still takes a `String` or a `&str`.

**Before (`{X.Y}`):**

```rust,ignore
async fn handler(Tenant(tenant_id): Tenant) -> String {
    let org: i64 = tenant_id.parse()?;
    render(&tenant_id);
    NewRow { tenant_id, ..row }
}
```

**After (`{(X+1).0}`):**

```rust,ignore
async fn handler(Tenant(tenant_id): Tenant) -> String {
    let org: i64 = tenant_id.as_str().parse()?;
    render(tenant_id.as_str());
    NewRow { tenant_id: tenant_id.into_string(), ..row }
}
```

`col.eq(&tenant_id)` in a Diesel query, `assert_eq!(tenant_id, "acme")` and
`format!("{tenant_id}")` compile unchanged. A hand-written Diesel struct can
declare `tenant_id: TenantId` instead of `String`.
`TenantId::current()` replaces
`CURRENT_TENANT.try_with(Clone::clone).ok().flatten()`.

**Automation:** `manual` — the compiler names each site, and the fix is
`.as_str()` or `.into_string()`.

### Database: `#[repository]` keys need their `repository-*` features

**Why:** three keys of `#[repository]` are now default-on features of
`autumn-web`: `api = "/path"` is `repository-api`, `retention(..)` is
`repository-retention`, and `position(..)` is `repository-position`. An app
that does not use a key can turn its feature off, and
`autumn-macros-repository` then compiles without that key's code.

**You are affected only if your `autumn-web` dependency sets
`default-features = false` and a `#[repository]` uses one of these keys.** A
default build is unchanged. In an affected build the key is a compile error
that names its feature. Add the feature of each key you use.

**Before (`{X.Y}`):**

```toml
autumn-web = { version = "{X.Y.Z}", default-features = false, features = ["db", "postgres"] }
```

**After (`{(X+1).0}`):**

```toml
autumn-web = { version = "{X.Z.0}", default-features = false, features = ["db", "postgres", "repository-api", "repository-retention", "repository-position"] }
```

**Automation:** `manual` — a `Cargo.toml` feature list, which `autumn upgrade` does not edit.

### Tenancy: framework lookups take `&TenantId`

**Why:** the second stage of [ADR 0057](../adr/0057-typed-tenant-id.md).
A lookup by tenant takes a `&TenantId`, so a hostname or a user id cannot be
passed in its place.

**You are affected if you call** `CellRouter::for_tenant` / `url_for`,
`CustomDomainRegistry::list_for_tenant` / `record_issuing_for` /
`remove_tenant`, `offboard_tenant`, `CustomDomainPruner::offboard_tenant_domains`,
or `autumn_billing::gate::scope_identity`, or you read `RequestCost::tenant`.
`CustomDomainRegistry::register`, `RequestCost::with_tenant`,
`SearchFilter::tenant`, `set_tenant_id` and the plugin `for_tenant` take
`impl Into<TenantId>` and need no change.

**Before (`{X.Y}`):**

```rust,ignore
let url = router.url_for("acme", "/orders");
let domains = registry.list_for_tenant(&tenant_string);
let id = scope_identity(tenant, &user_id);
```

**After (`{(X+1).0}`):**

```rust,ignore
let url = router.url_for(&TenantId::new("acme"), "/orders");
let domains = registry.list_for_tenant(&tenant_id); // from the `Tenant` extractor
let id = scope_identity(&tenant_id, &user_id);
```

**Automation:** `manual` — the compiler names each call.

### Tenancy: `CURRENT_TENANT` holds `Option<TenantId>`

**Why:** the third stage of [ADR 0057](../adr/0057-typed-tenant-id.md). The
task-local holds the same type as the `Tenant` extractor and
`TenantId::current()`.

**You are affected if you read or scope** `autumn_web::tenancy::CURRENT_TENANT`
directly, or build a `TenantPropagatingBody`. Code that uses
`TenantId::current()`, `with_tenant` or the `Tenant` extractor needs no change.

**Before (`{X.Y}`):**

```rust,ignore
let tenant: Option<String> = CURRENT_TENANT.try_with(Clone::clone).ok().flatten();
CURRENT_TENANT.scope(Some("acme".to_owned()), work).await;
```

**After (`{(X+1).0}`):**

```rust,ignore
let tenant: Option<TenantId> = TenantId::current();
with_tenant("acme", work).await;
```

**Automation:** `manual` — the compiler names each site. Read with
`TenantId::current()` and scope with `with_tenant`.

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

### Widgets: `from_thread` and `from_spec` are trait methods

**Why:** the social widgets moved to autumn-ui, which has no autumn-web
dependency. `CommentView::from_thread` and `CommentThread::from_spec` read
autumn-web's `#[commentable]` types, so autumn-web now gives them as the
methods of two traits.

**Before (`{X.Y}`):**

```rust
use autumn_web::widgets::{CommentThread, CommentView};

let cfg = CommentThread::from_spec("comments", "/comments/Post/1", &spec);
let views = CommentView::from_thread(&page.nodes);
```

**After (`{(X+1).0}`):**

```rust
use autumn_web::widgets::{CommentThread, CommentThreadFromSpec, CommentView, CommentViewFromThread};

let cfg = CommentThread::from_spec("comments", "/comments/Post/1", &spec);
let views = CommentView::from_thread(&page.nodes);
```

**Automation:** `manual` — the call sites stay the same; only the trait
must be in scope. Code that imports `autumn_web::prelude::*` already has
both traits and needs no change. Without the prelude the compiler names
the missing trait (`error[E0599]: no function or associated item named
\`from_thread\``) and suggests the `use` line.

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
- **Experimental surface changed:** `fleet` adds
  `install_replication(&state, &fleet, &config)`, `ReplicationInstall` and
  `InstallReplicationError` (with the `sqlite` feature). An engine plugin
  calls it in `on_startup`, after `DatabaseFleet::with_engine`. Then its
  fleet gets the replica of `[replication]`, as `[database.fleet]` does.
  Replace a hand-built `FleetReplication` with it. Without it, a fleet with
  ownership logs a warning at its first open.
- **Experimental surface changed:** `fleet` lets an app run several fleets
  (issue #3826). Name your plugin's fleet with `DatabaseFleet::named` when
  the app may also run `[database.fleet]`, or the second
  `install_replication` returns `RootInUse`. `RootInUse` has a new `name`
  field, and the new `FleetRootShared` refuses two fleets on one root.
  Replace a hand-built `FleetOwnership` with
  `fleet::join_ownership(&state, &fleet, ownership_config)`: two
  `FleetOwnership`s on one store share their rows, so the release of one
  ended the lease of the other. Stop the fleet's `spawn_ownership` loop
  before `release_ownership`: the last fleet to call it releases the ranges.
- **Experimental surface changed:** `db::fleet_engine` adds
  `ShipMode::Log { every, base_every }`, continuous replication for an
  engine plugin, and the `FleetEngine` methods `log_base`, `read_log`,
  `log_shipped` and `replay_log` with the types `LogPosition`, `LogBase`,
  `LogRead` and `LogRecord`. The new methods have defaults that refuse
  with `NotReplicated`, so an engine in `Generations` or `Rebuild` mode
  needs no change. To replicate an engine's own log, implement the four
  methods and return `ShipMode::Log`. See "Log mode" in
  `docs/guide/sqlite-fleet.md`. A lake sink for such an engine replays
  `LakeMember::log` on the restored base before it reads it. The
  conformance kit adds `fleet-log-replay`, which skips outside `Log` mode.
- **Experimental surface changed:** `install_replication` reads
  `replica_key` from the section. `InstallReplicationError` adds
  `ReplicaKey` (a template that breaks a rule) and `ReplicaKeyInUse` (two
  fleets whose replica keys can meet). `FleetReplication::with_replica_key`
  and `FleetLake::with_replica_key` set a template in code.
- **New stable surface:** {additive APIs plugin authors can now rely on — or
  "none". These are not breaking; they are why a plugin author reads this
  section for the good news too.}
- **Declared range to move to:** each release, bump the literal in
  `Plugin::contract`'s `.autumn_web("…")` to the new series (or write it with
  `lockstep_range(env!("CARGO_PKG_VERSION"))` if the plugin releases in
  lockstep with the framework) and re-run
  `autumn plugin-check --plugin-name <your-plugin>`. The examples in the
  `Plugin::contract` and `plugin_contract` rustdoc now name `"0.11"`, the
  series 0.11.0 opened; copy the shape, not the literal.

## Compiler error cheat sheet

Paste the most common errors a user will hit and the fix. This is the
single most valuable section of the guide — keep it factual and short.

| Error message (truncated) | Where you see it | Fix |
|---------------------------|------------------|-----|
| `error[E0432]: unresolved import \`autumn_web::foo\`` | module reorganized | `use autumn_web::<new path>;` |
| `error[E0061]: this function takes 2 arguments but 1 was supplied` | `App::run` added a parameter | see [Breaking changes › {Area}] |

## Configuration changes

- New key `[database.fleet] replica_key`, and its override
  `AUTUMN_DATABASE__FLEET__REPLICA_KEY`. Not set, the replica keys do not
  change.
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
