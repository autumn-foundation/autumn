# Release Walkthroughs

A narrative tour of each release: what changed, why, and what it looks like in
an application. These sit alongside — not instead of — the two documents that
are gates rather than prose:

- [`CHANGELOG.md`](../../CHANGELOG.md) is the complete, entry-by-entry record.
- [`docs/migrations/`](../migrations/README.md) is the upgrade path, and is
  enforced by `scripts/check-migration-guides.sh`.

A walkthrough is neither. It is the document you send someone who asks "what's
new in this one?" and does not want 145 changelog entries.

## Index

- [`0.12.0.md`](0.12.0.md) — *Typed tenants, new wires*: HTTP/3 and iroh
  transports with post-quantum key exchange on every framework TLS
  connection; typed tenant ids; the `autumn-ui` design crate with
  `autumn dev --ui` and the same widgets at the edge; canary, SLO and log
  verdicts from the access log with the new `autumn-sketch` crate.
- [`0.11.0.md`](0.11.0.md) — *Trust less, contract more*: the tenant
  header and edge request headers are untrusted by default; events and
  outbox messages are wire contracts, with protobuf and Avro exports and
  outbox delivery to another service; a Postgres role and schema per
  boundary; a fleet engine seam with memory budgets and generation shipping;
  role-aware background tasks and one Kubernetes workload per role.
- [`0.10.0.md`](0.10.0.md) — *Pay for what you use, run it in more shapes*:
  module and widget-family features, optional `jwt` and `push`; named role
  presets, capabilities and route groups mounted per role; design tokens v2
  with dark mode, a keyboard core, popovers, drawers, tooltips and widget
  packs; SQLite fleet replica deletes, restore checks and lake queries.
- [`0.9.0.md`](0.9.0.md) — *Stay up under load*: load shedding,
  retry budgets and deadlines on by default, adaptive admission control and
  per-tenant bulkheads; a
  transactional outbox, fenced leases and once-only scheduler ticks; SQLite
  fleets with one database per tenant; MCP Tasks and progressive discovery.
- [`0.8.0.md`](0.8.0.md) — *Prove it, then run it anywhere*: simulated
  networks and build-time query budgets, SQLite as a full backend, `Money`,
  ledgered and confidential data, mTLS and DNS-01 certificates, shadow deploys,
  and capability-sandboxed plugins.
- [`0.7.0.md`](0.7.0.md) — *Ship it, then prove it*: host-preparing deploys and
  fleets, deterministic simulation testing, `#[translatable]` /
  `#[commentable]` / `#[votable]` / `position`, failure-capsule replay,
  call-site metrics, and a request path that allocates ~59% less.

## Writing one

Cut it with the release, after the CHANGELOG section is finalised, and link it
from the release's migration guide *At a glance* header. Keep it thematic —
group by what a reader is trying to do, not by changelog category — and quote
real numbers and real API spellings from the changelog rather than
paraphrasing them.
