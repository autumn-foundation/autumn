# Devtools Protocol

Autumn knows what happened on the server for every request: the route and
handler, the SQL it ran, whether that SQL was an N+1, the error it ended in,
and the auth rule in front of it. In the `dev` profile, Autumn can serve all
of that as a JSON and Server-Sent Events feed at `/_autumn/devtools`. The
Autumn panel for Chrome devtools reads the feed and matches each server
record to the browser's own request by `X-Request-Id`, so one click on an
htmx button shows its handler, queries and errors in one place.

This page covers the server side: turning the feed on, what it records, who
may read it, and the wire format for anyone writing a client.

---

## Turn it on

```toml
# autumn.toml
[dev]
devtools = true
```

Then run the app with `autumn dev`. The log shows one line when the feed is
mounted:

```text
INFO Serving the devtools protocol: open Chrome DevTools → Autumn protocol="autumn-devtools/1" path="/_autumn/devtools"
```

The feed is served only when **all three** hold:

- the profile is `dev`;
- the binary is a debug build (`debug_assertions` on); and
- `[dev] devtools = true`.

A production profile or a release build never mounts it: there is no route
under `/_autumn/devtools` and no recorder in the request path. During the
0.12 beta it is off by default.

---

## What is recorded

One record per request, kept in a ring buffer of `[dev] inspector_capacity`
records (default 100), the same size as the [request inspector](dev-inspector.md).

| Field | Source |
| --- | --- |
| `id` | The response's `X-Request-Id`, the join key with the browser |
| `method`, `path` | The request; filtered query values are `[FILTERED]` |
| `route`, `handler` | The matched route pattern; the handler from the [architecture graph](architecture-graph.md) |
| `status`, `total_ms` | The response, timed to its headers |
| `queries`, `db_ms`, `n_plus_one` | Every SQL statement the request ran through `Db`, plus any recorded with `RequestInspector`, and the N+1 template the inspector would flag |
| `htmx` | `HX-Trigger`, `HX-Target`, `HX-Current-URL` and the other htmx request headers, and the `HX-Trigger`/`HX-Reswap`/`HX-Retarget`/`HX-Redirect` response headers |
| `error` | The framework error's status, message, Problem Details type and backtrace |

The record keeps at most 500 statements; the rest are counted in
`queries_dropped` and timed in `db_ms`.

The protocol's own requests, the inspector UI and the `/__autumn` live-reload
endpoints are not recorded.

### SQL bind values are hidden by default

A bind value has no name the parameter filter could match, so a password in
an `INSERT` would reach the panel. Bind values are dropped unless you ask for
them:

```toml
[dev]
devtools_sql_params = "show"   # default: "hide"
```

### Redaction

Query strings and `HX-Current-URL` go through the same parameter filter as
the logs and the [dev error overlay](dev-error-overlay.md):
`[log] filter_parameters`, the defaults (`password`, `token`, `secret`,
`authorization`, …), and every encrypted or confidential column.

---

## Who may read it

The dev server's port is reachable from every website the developer visits.
The feed answers a request only when all three rules hold:

1. **Host.** The `Host` header is `localhost`, `127.0.0.1`, `[::1]`, any
   `*.localhost` or `*.test` name, or a name in
   `[dev] devtools_allowed_hosts`. A page on `evil.example` that rebinds its
   DNS name to `127.0.0.1` still sends `Host: evil.example`.
2. **Marker.** The request carries `X-Autumn-Devtools: 1`. A web page cannot
   send that header without a CORS preflight, and the preflight is refused.
3. **Origin.** `Origin` is absent, this server's own origin, or a
   `chrome-extension://` origin. List extension ids in
   `[dev] devtools_extension_ids` to admit only those.

Anything else is a `403` with no CORS headers.

```toml
[dev]
devtools_allowed_hosts = ["myapp.internal"]     # added to the local defaults
devtools_extension_ids = ["abcdefghijklmnop"]   # empty: any extension
```

Every setting has an environment override:
`AUTUMN_DEV__DEVTOOLS`, `AUTUMN_DEV__DEVTOOLS_SQL_PARAMS`,
`AUTUMN_DEV__DEVTOOLS_ALLOWED_HOSTS` and
`AUTUMN_DEV__DEVTOOLS_EXTENSION_IDS` (comma-separated).

---

## The wire format

The protocol is `autumn-devtools/1`. The Rust types live in the
`autumn-devtools-core` crate (re-exported as `autumn_web::devtools::protocol`).
Every endpoint is `GET`, answers `Cache-Control: no-store`, and sends errors as
RFC 7807 Problem Details.

### Discovery

Every recorded dev response carries:

```text
X-Autumn-Devtools: v=1; path="/_autumn/devtools"; boot="01JB2K7Q…"
```

`boot` changes on every server start, so a client can tell a restart from a
quiet server.

### Endpoints

| Endpoint | Answers |
| --- | --- |
| `/_autumn/devtools/hello` | `protocol`, `autumn_version`, `app`, `profile`, `boot`, `capabilities`, `buffer_capacity`, `sql_params` |
| `/_autumn/devtools/requests?since_seq=N` | `{ boot, oldest_seq, newest_seq, records, gap }`: summaries after `N`, oldest first |
| `/_autumn/devtools/requests/{request_id}` | One full record, with the error's stack frames and source context; `404` of type `…/devtools/evicted` once it left the buffer |
| `/_autumn/devtools/events` | Server-Sent Events (below) |
| `/_autumn/devtools/route?method=GET&pattern=/r/{slug}` | `{ handler, location, auth, reads, writes, impact_link }` from the architecture graph; `503` when the app serves no graph |

`capabilities` lists `requests` and `events`, plus `sql` (the `db` feature),
`build` (running under `autumn dev`) and `route` (a graph is served).

### Events

`/events` streams:

| Event | `id:` | Data |
| --- | --- | --- |
| `boot` | – | `{ boot, protocol }`, always first |
| `request` | its `seq` | The record's summary |
| `error` | – | `{ id, seq, status, message }`, sent just before its `request` event |
| `build` | – | `{ version, ok, stale, diagnostics }` from `autumn dev`'s last build |
| `gap` | – | `{ from, to }`: records the client asked for that were evicted |

Resume with `Last-Event-ID: <seq>` or `?since_seq=<seq>`. Add `?boot=<boot>`
so a cursor from an earlier server run starts over instead of skipping
records. The client receives every held record after its cursor, in order,
and one `gap` naming exactly what it lost; nothing is skipped silently.

Read the stream with `fetch` and a `ReadableStream`: `EventSource` cannot send
the `X-Autumn-Devtools` header.

```sh
curl -N -H 'X-Autumn-Devtools: 1' http://localhost:3000/_autumn/devtools/events
```

### Versioning

Within a major version, fields are only added and both sides ignore fields
they do not know. A client supports the current major and the one before it.

---

## What the panel shows when it cannot connect

The panel words its empty states exactly, so they can be searched:

| Message | Fix |
| --- | --- |
| This page is not served by Autumn. | – |
| Autumn 0.12.0 is running in the "prod" profile. DevTools data is only served by autumn dev. | Run `autumn dev` with `[dev] devtools = true` |
| This app speaks autumn-devtools/2; this extension speaks /1. Update the extension. | Update whichever side the message names |
| Server record no longer held: the dev buffer keeps the last 100 requests ([dev] inspector_capacity). | Raise `[dev] inspector_capacity` |

---

## Correctness

The buffer, redaction, the guard and the panel's row join are pure functions
in `autumn-devtools-core`. Each rule has a Verus model in `verification/`
and a proptest:

| Rule | Model |
| --- | --- |
| The buffer holds at most its capacity, numbers strictly increase, only the oldest is evicted; a resuming client gets everything after its cursor or a gap | `devtools_ring.rs` |
| Every filtered value leaves as `[FILTERED]`; redaction is idempotent | `devtools_redact.rs` |
| The row join is commutative, associative and idempotent; two server runs never merge | `devtools_join.rs` |
| The guard accepts exactly when the host, marker and origin rules hold | `devtools_guard.rs` |

See [ADR 0055](../adr/0055-devtools-protocol.md) for the design.
