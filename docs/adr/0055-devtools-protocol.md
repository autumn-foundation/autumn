# ADR 0055: A Dev-Only Devtools Protocol, Guarded by Host, Header and Origin

- Status: Accepted
- Date: 2026-12-01
- Deciders: Autumn maintainers
- Tags: dev-experience, security, protocol, verification

## Context

Autumn already records almost everything a developer wants to see about one
request: the inspector's ring buffer holds the route, status and SQL with
its N+1 template; `Server-Timing` puts totals in the Network panel; the dev
error overlay shows the stack; `/actuator/graph` knows each route's auth and
tables. Each lives in a different place. On an htmx page that fires a dozen
fragment requests, tying one swap back to its handler and SQL means switching
between three or four of them. htmx does not swap a 4xx/5xx response by
default, so a failed fragment can leave the page unchanged with nothing
shown.

The Autumn devtools PRD proposes a Chrome devtools panel. The panel needs a
feed from the server that it can join to the browser's own requests. That
feed carries SQL text and stacks over a port on `localhost`, which every
website the developer visits can try to reach.

## Options

Where the developer sees it:

1. Upgrade `/_autumn/inspect` with live updates and request-id search. Cheap
   and works in every browser, but it is still a second tab and cannot see
   whether htmx swapped a response.
2. Inject a debug toolbar into dev HTML. It changes the DOM under test
   (system tests, a11y checks, swaps), cannot ride on a fragment, and fights
   the app's CSP.
3. Pack a summary into response headers only. Header size limits leave out
   SQL text, stacks and compile errors; `Server-Timing` already carries the
   part that fits.
4. A dev-only JSON and SSE protocol plus a devtools panel that reads it.

How the protocol is guarded:

1. A per-boot secret token on every call. `EventSource` cannot send it, the
   token has to reach the panel somehow, and it can leak in a log.
2. Host, header and origin rules, with no secret.

Where the shared logic lives:

1. TypeScript in the extension and Rust in the server: two definitions of
   every type, and no proofs.
2. One Rust crate, `autumn-devtools-core`, built native for the server and
   `wasm32` for the panel.

## Decision

Protocol option 4, guard option 2, core option 2.

- The protocol is mounted at the fixed path `/_autumn/devtools` with five
  `GET` endpoints: `hello`, `requests`, `requests/{request_id}`, `events`
  (Server-Sent Events) and `route`. Every dev response carries
  `X-Autumn-Devtools: v=1; path="…"; boot="…"` so the panel can find it.
- It is mounted only behind a `DevProof`, which only `DevProof::mint` makes:
  the `dev` profile, a debug build, and `[dev] devtools = true`. A release or
  production build has no route and no recorder layer. `devtools` is off by
  default for the 0.12 beta.
- The guard accepts a request exactly when the `Host` is a local name
  (`localhost`, `127.0.0.1`, `[::1]`, `*.localhost`, `*.test`, or
  `[dev] devtools_allowed_hosts`), the request carries
  `X-Autumn-Devtools: 1`, and the `Origin` is absent, this server, or a
  `chrome-extension://` origin (limited to `[dev] devtools_extension_ids`
  when set). A refusal is a 403 with no CORS headers. The custom header
  forces a preflight from any web page, and the preflight is refused; the
  `Host` rule defeats DNS rebinding. The panel streams with `fetch`, which
  can send the header.
- SQL bind values are hidden by default (`devtools_sql_params = "hide"`). A
  bind has no key the parameter filter could match, so a password in an
  `INSERT` would otherwise reach the panel. This follows "security defaults,
  not security blocks": `"show"` is an explicit opt-in, never removed.
- Query strings and `HX-Current-URL` pass through the same
  `ParameterFilter` as the logs and the error overlay.
- The recorder is its own layer, outermost, with its own task-local SQL
  capture lane in the database instrumentation. It does not borrow the test
  harness's capture lane, so a test that scopes that lane around the same
  request still sees every statement.
- The protocol is versioned by its major (`autumn-devtools/1`). Within a
  major, fields are only added and both sides ignore unknown ones. The panel
  supports the current major and the one before.

## Invariants

| ID | Rule | Enforced by |
| --- | --- | --- |
| I1 | The buffer holds at most its capacity; sequence numbers strictly increase; only the oldest is evicted | `verification/devtools_ring.rs`, proptest |
| I2 | No devtools route or layer exists outside dev and debug builds | `DevProof`, integration tests |
| I3 | Every filtered value leaves as `[FILTERED]`; redaction is idempotent | `verification/devtools_redact.rs`, proptest |
| I4 | The row join is commutative, associative and idempotent; boots never merge | `verification/devtools_join.rs`, proptest |
| I5 | The guard accepts exactly when the host, marker and origin rules hold | `verification/devtools_guard.rs`, table tests |
| I6 | A resuming client gets every held record after its cursor, or a gap naming what it lost | `verification/devtools_ring.rs`, proptest, SSE tests |
| I7 | The panel keeps at most 1,000 rows and evicts the oldest | proptest |

## Consequences

- The endpoint path, the header name and the event names are public
  contracts once the extension is listed. Treat them as one-way doors from
  0.13.
- The capacity is the inspector's (`[dev] inspector_capacity`), so the two
  views agree. A capacity of 0 still leaves devtools one record.
- Two spellings of one host (`localhost` and `127.0.0.1`) are two origins.
  A page served from one and a panel fetching the other is refused; the
  panel uses the inspected page's own origin.
- A response without `X-Request-Id` is still recorded, under an id no
  browser holds; it shows as server-only.
