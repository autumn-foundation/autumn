# Edge capsules — running read-path routes at the CDN

An Autumn app is a native binary at one origin. Some of what it serves does not
need to be: a marketing page, a product listing, a public profile — reads whose
answer is a function of the request and, at most, a cached value. Those can run
at a CDN edge, close to the reader, while the origin keeps serving everything
else.

Autumn's answer is an **edge capsule**: a portable `wasm32-wasip1` artifact
built from your *existing* handlers by the same `autumn build`, with no second
codebase, no vendor SDK, and no rewrite. The origin binary stays the authority —
it still serves every route, including the edge ones — so anything the capsule
cannot answer falls through to it, and you write no glue for that.

Worked example: [`examples/edge-greeting`](../../examples/edge-greeting).
Design record: [ADR-0011](../adr/0011-edge-capsule-read-lane.md).

> **Experimental (issue #1790, first slice).** The `#[edge]` macro surface, the
> `autumn-edge` API, and the wire protocol are not covered by the stability
> policy yet. See [STABILITY.md](../../STABILITY.md).

## In one page

```rust
// src/handlers.rs — compiles for the host AND for wasm32-wasip1
use autumn_edge::prelude::*;

#[get("/greet/{name}")]
#[edge]
pub async fn greet(Path(name): Path<String>) -> String {
    format!("Hello, {name}!")
}

pub fn edge_routes() -> Vec<EdgeRoute> {
    edge_routes![greet]
}
```

```rust
// src/bin/edge-capsule.rs — the whole of a capsule's main
fn main() {
    autumn_edge::serve(my_app::handlers::edge_routes());
}
```

```rust
// src/main.rs — the origin, unchanged except that it also mounts `greet`
autumn_web::app()
    .routes(routes![my_app::handlers::greet, /* … */])
    .run()
    .await;
```

```sh
autumn build     # native binary + target/wasm32-wasip1/release/edge-capsule.wasm
```

That is the whole opt-in: an attribute, a registration macro, a three-line bin.

## The two lanes

```text
           ┌──────────── edge (wasm32-wasip1) ────────────┐
 request → │ capsule: same axum router, same handler code │ → response
           └───────────────────┬──────────────────────────┘
                               │ cannot serve this
                               ▼
           ┌──────────── origin (native binary) ──────────┐
 request → │ the whole app: db, sessions, auth, writes    │ → response
           └──────────────────────────────────────────────┘
```

The edge lane is a *subset* router built from the same `axum` (and therefore the
same `matchit`) the origin uses, from the same path patterns. Path matching
parity is true by construction rather than by a second implementation that has
to be kept honest: percent-encoding, `%2F` inside a segment, trailing slashes
and `{param}` capture all behave identically because it is literally the same
matcher.

The origin still mounts every edge route. That is what makes fallthrough free:
a request the edge declines is forwarded upstream unchanged and lands on a route
that was always there.

## Writing an edge route

### The edge-safe module rule

An `#[edge]` handler lives in a module that compiles for `wasm32-wasip1`, where
`autumn-web` is **not in the dependency graph at all**. Two rules follow, and
the compiler enforces both:

1. **Only `#[edge]` routes in that module.** A plain `#[get]` emits a native
   companion that names `::autumn_web`, and the wasm build stops on it. Put
   origin-only routes in a different module, gated with
   `#[cfg(not(target_arch = "wasm32"))]`.
2. **Import from `autumn_edge`.** `autumn_edge::prelude` carries the route
   macros and exactly the extractors the edge can mediate.

```rust
// src/lib.rs
pub mod handlers;                          // edge-safe: #[edge] GET routes only

#[cfg(not(target_arch = "wasm32"))]
pub mod origin;                            // anything autumn-web offers
```

The manifest splits the same way — this is what keeps tokio, hyper and diesel
out of the capsule:

```toml
[dependencies]
autumn-edge = "0.12"

[target.'cfg(not(target_arch = "wasm32"))'.dependencies]
autumn-web = { version = "0.12", features = ["edge"] }
```

Move `diesel_migrations` and `mimalloc`, which `autumn new` wrote, to the second
table too. They are for the origin binary. Keep `maud` in `[dependencies]` if an
edge handler uses `html!`.

### What an edge handler may use

| Available | Not available |
| --- | --- |
| `Path`, `Query`, `HeaderMap` | sessions, auth, CSRF, flash, step-up |
| `EdgeCache` (a mediated KV read) | a database, a repository, writes of any kind |
| any pure rendering: autumn-ui pages and widgets (feature `ui`), or your own maud markup | `Clock`, `Rng`, outbound HTTP, the filesystem |

This is enforced by the type system, not by review. An edge handler must be an
`axum` handler over the unit `EdgeState`, so an extractor that needs real
application state cannot satisfy the `EdgeHandler` bound, and the diagnostic
names the fix:

```text
error[E0277]: `fn(Db) -> impl Future {dashboard}` cannot serve as an `#[edge]` handler
   = note: edge handlers may use extractors that work for any state (e.g. `Path`,
           `Query`, `HeaderMap`, `EdgeCache`) and must not use native-only
           extractors (e.g. `Db`, `Session`, `Clock`, `Rng`)
   = note: remove `#[edge]` from this route, or replace the offending extractor
```

### What the macro refuses

`#[edge]` is a marker like `#[public]`: it injects no runtime guard and does not
rewrite your handler. It refuses, at compile time, every combination the edge
lane could not honour:

| You wrote | Why it is refused |
| --- | --- |
| `#[post]` / `#[put]` / `#[delete]` + `#[edge]` | the edge lane is read-path only; the origin is the authority for every write |
| `#[secured]` / `#[authorize]` / `#[step_up]` / `#[throttle]` + `#[edge]` | the capsule has no session, no auth state, and no shared rate counter |
| `#[intercept(...)]` + `#[edge]` | interceptor layers are origin-only tower middleware; the capsule mounts the bare handler, so the two lanes would serve different bytes |
| an `Extension<T>` parameter + `#[edge]` | the capsule installs no request extensions (`EdgeCache` is the one mediated seam); a missing extension would be served as a 500 instead of falling through |
| `#[static_get]` + `#[edge]` | the route is already pre-rendered and served CDN-side; a capsule adds nothing |
| `#[ws]` / `#[oauth2_callback]` + `#[edge]` | neither is a read-path GET |
| `#[edge(needs(db))]` | `kv` is the only capability the host mediates today |

Attribute order does not matter: `#[edge]` above or below the route macro
produces the same route.

## The one mediated seam: `EdgeCache`

An edge handler that could only render from its request would be a template
engine. The seam that makes the lane useful — and the one that makes *one*
handler source run on two substrates — is a key/value read:

```rust
#[get("/note/{key}")]
#[edge(needs(kv))]
pub async fn note(Path(key): Path<String>, cache: EdgeCache) -> String {
    match cache.get_string(&key) {
        Some(note) => format!("{key}: {note}"),
        None       => format!("{key}: (not cached at this replica)"),
    }
}
```

`EdgeCache` arrives through a request extension, so it works for any state type:

| Substrate | What is behind it | Installed by |
| --- | --- | --- |
| Origin | `CacheEdgeKv` over the app's own `Cache` | `AppBuilder::with_edge_kv(...)` (feature `edge`) |
| Edge | a dialogue-backed reader — each `get` is a round trip to the host | the capsule runtime, when the host provides `kv` |

```rust
// src/main.rs
autumn_web::app()
    .routes(routes![/* … */])
    .with_edge_kv(Arc::new(CacheEdgeKv::new(cache)) as Arc<dyn EdgeKv>)
    .run()
    .await;
```

### `EdgeKv` is not a database

It is a replica-local, opportunistic read accelerator in the sense of
[ADR-0004](../adr/0004-externalize-distributed-runtime-state.md) category 2, and
the trait's shape says so — one method, `get`, returning bytes:

- **Reads only.** There is no `put`. The origin owns every write.
- **A miss is always legal.** `None` is a normal answer, not an error. A correct
  handler renders something sensible on a miss, because a different edge replica
  may not have the key yet.
- **Staleness is expected.** No coherence protocol, no invalidation broadcast,
  no read-your-writes across replicas.
- **Never authoritative.** Anything a user's money, permissions or safety
  depends on is a read the origin must serve.

The origin publishes to the seam by doing what it already does: `CacheEdgeKv`
reads through the same `insert_cached` / `get_cached` serde path the rest of the
framework writes through, so caching bytes under a key *is* publishing them.

### The capability check runs before dispatch

`#[edge(needs(kv))]` travels with the route and is checked against the host's
`provided_capabilities` **before** the handler runs. A route whose seam this host
cannot mediate never executes a single line of handler code — it falls through
instead. Half-executing a handler and then discovering it needs a KV is how you
get a duplicated side effect.

## Pages with autumn-ui

autumn-ui depends on maud only, so it compiles for `wasm32-wasip1`. Turn on
the `ui` feature of `autumn-edge` and an `#[edge]` route renders the same
document shell, design tokens and widgets as the origin:

```toml
[dependencies]
autumn-edge = { version = "0.12", features = ["ui"] }
maud = "0.28"   # `html!` names the maud crate; no feature needed
```

```rust
use autumn_edge::prelude::*;
use autumn_edge::ui::Document;
use autumn_edge::ui::widgets::{AlertVariant, alert};

#[get("/page/{name}")]
#[edge]
pub async fn page(Path(name): Path<String>, assets: EdgeAssets) -> Html<String> {
    let body = maud::html! {
        h1 { "Hello, " (name) }
        (alert(AlertVariant::Info, maud::html! { "Served at the edge." }))
    };
    Html(
        Document::new("Hello", body)
            .stylesheet("/static/css/autumn.css")
            .script(autumn_edge::ui::scripts::HTMX_JS_PATH)
            .render(&assets)
            .into_string(),
    )
}
```

`EdgeAssets` gives each asset the URL the origin gives it. That is what keeps
the page byte-identical on both lanes:

| Substrate | Behind `EdgeAssets` | Installed by |
| --- | --- | --- |
| Origin | `autumn_web::assets::Fingerprinted`: the manifest (release builds and embedded assets), the framework scripts, plugin bundles | autumn-web, feature `edge`: the default of every route (`EdgeAssets::install_origin_default`) |
| Edge | the asset map `autumn build` baked into the capsule | `autumn_edge::serve` |

`autumn build` runs the origin binary with `AUTUMN_DUMP_ASSET_MAP=<path>`. The
binary writes every path it hashes, with its URL, and exits. The capsule
build gets the file as `AUTUMN_EDGE_ASSET_MAP`, and autumn-edge's build script
bakes it in. Capsule and origin come from one build, so the URLs match.

A capsule built without a map (a plain `cargo build`) installs no
`EdgeAssets`. A route that takes it falls through to the origin. It never
links a URL the origin would not link. A widget family behind an autumn-ui
feature (`widgets-charts`, …) needs that feature: add
`autumn-ui = { version = "0.12", features = ["widgets-charts"] }`.

### Theme and CSRF on an edge page

The capsule gets no `Cookie` header, so it cannot read the `autumn.theme`
cookie or the CSRF token. The browser fills both in:

```rust
use autumn_edge::ui::csrf::csrf_input_from_origin;

let body = maud::html! {
    form method="post" action="/feedback" {
        (csrf_input_from_origin())   // first in the form
        textarea name="note" {}
        button { "Send" }
    }
};
Document::new("Hello", body)
    .theme_from_cookie()   // blocking `autumn-theme.js`, first in <head>
    .csrf_from_origin()    // empty csrf-token meta + deferred `autumn-csrf.js`
    .render(&assets);
```

- **Theme.** `autumn-theme.js` reads `autumn.theme` as the server does and
  sets `data-theme` on `<html>` before the first paint. A `data-theme` the
  page already has stays.
- **CSRF.** The token slots render empty, with the `data-autumn-csrf` mark.
  `autumn-csrf.js` asks the origin once, at `GET /_autumn/csrf`, after the
  page's load event (until then a subresource answer can still replace a
  new visitor's CSRF cookie), and fills
  each slot with the token, the field name and the header name. The answer
  is `no-store`. A form submit or an htmx request of any verb that starts
  before the answer waits for it: a read's answer would otherwise set a new
  cookie after the token arrived. An `hx-confirm` question still shows.
- The origin mounts `/_autumn/csrf` when `security.csrf.enabled` is on. The
  CSRF layer runs first: it sets the cookie when there is none, so the token
  always matches the cookie. With CSRF off the route is not there, the
  script fills nothing, and nothing checks the form.
- The write itself goes to the origin, as every write does.

The origin answers `Accept: text/markdown` on an HTML page with a Markdown
copy (`[aeo] markdown`, on by default), and varies each page on `Accept`. The
capsule does not convert. So for a `200` UTF-8 HTML answer or a `304`, a
request whose `Accept` names `text/markdown` falls through (`capsule_error`)
and the origin negotiates it. Every other page answer, and each `304`, gets
`Vary: Accept` as at the origin. With `[aeo] markdown = false` the edge still adds the
header; that costs cache hits, not correctness.

## Failure is a fallthrough

Every way the edge can fail to answer lands in one channel, and the host
forwards the original request upstream:

| Reason | When | What the origin does |
| --- | --- | --- |
| `unknown_route` | no edge route matches the path | serves it, or 404s — its answer either way |
| `method_not_edge_eligible` | anything but `GET`/`HEAD` | runs the real handler |
| `missing_capability` | the route needs a seam this host did not provide | serves it, because the origin has the seam |
| `capsule_error` | a trap (a panic), a malformed frame, an unsupported wire version | its normal error handling — a panicking handler becomes the origin's 500 page, not a broken edge response |

None of these require author-written glue. `autumn edge serve` (below) is a
host that does the forwarding. A handler can also decline
explicitly by setting the `x-autumn-edge-fallthrough` response header to one of
those reasons; the runtime converts it and never lets the header — or that
response's body — reach the wire.

## Byte-identity: what is actually guaranteed

> **The claim.** For a request the edge serves, the capsule and the origin
> binary **of the same build** produce the same status, the same body bytes, and
> the same headers *after projection*.

Taken literally, "identical headers" is unachievable and, worse, untestable: the
origin stamps a `Date`, a request id and server-timing spans onto every
response, none of which the edge has any business inventing. So the guarantee is
stated precisely, in one constant both the tests and this page read from —
`autumn_edge::conformance::VOLATILE_HEADERS`:

```text
content-security-policy · date · server-timing · set-cookie · x-request-id
```

Those are dropped from both sides before comparison, names are lowercased and
canonically sorted, and everything else must match exactly. **A header your
handler set is compared value-for-value** — the projection only excuses the
headers the origin's middleware stack adds and the edge lane structurally cannot
emit.

The origin's security middleware also sets static headers. The capsule does
not. The host sets them — `conformance::SECURITY_HEADERS`, and the CSP when
the CSP nonce is off:

```text
permissions-policy · referrer-policy · strict-transport-security
x-content-type-options · x-frame-options · x-xss-protection
```

A CORS layer can also set headers. When the origin's CORS policy is the same
for every route, the host can set them too (`autumn edge serve
--response-header`) — `conformance::CORS_HEADERS`:

```text
access-control-allow-credentials · access-control-allow-origin
access-control-expose-headers
```

So there are two comparisons:

| Comparison | Excused | Function |
| --- | --- | --- |
| raw capsule vs origin | volatile, security and CORS headers | `compare_capsule` |
| what the client gets from the host vs origin | volatile headers only | `compare` |

Both check headers in both directions. A header only one side sends is a
divergence. `compare` excuses the CSP, because a nonce changes it on each
request. With the nonce off, the conformance suite compares the CSP too.

The guarantee is scoped to one build. Two Autumn versions may render the same
handler differently (that is what a release is for); the promise is that *your*
origin and *your* capsule, built together, agree.

### Determinism is your half of the contract

Byte-identity only holds if the handler is a function of its request. The
framework removes the usual sources of drift — the `Clock` and `Rng` extractors
do not exist at the edge, and the *reference host* pins the WASI clock to zero
and seeds `random_get` deterministically — but a real edge host makes no such
promise, and a handler can still be non-deterministic:

- **`HashMap` / `HashSet` iteration order.** Rendering a map's entries in
  iteration order produces different bytes on different runs *and* different
  targets. Use `BTreeMap`, or sort before rendering. (`Query<Vec<(String,
  String)>>` rather than `Query<HashMap<..>>` also preserves repeated keys.)
- **Floats.** Formatting is deterministic in Rust and identical on both targets;
  *accumulating* floats in a different order is not. Fix the order.
- **`usize`.** Both targets in this slice are 32-bit-vs-64-bit different
  (`wasm32` has 32-bit pointers). Rendering a `usize` is fine; relying on
  `usize::MAX`, on a hash of a pointer, or on `size_of::<usize>()` is not.
- **Anything address-derived.** Pointer values, `{:p}`, and default `Hash`
  seeds differ per process.
- **Ambient time and randomness.** `SystemTime::now()`, `getrandom`, and
  anything built on them (`Timestamp::now()`, `Uuid::new_v4()`) compile at the edge —
  WASI provides both syscalls — and return whatever the host decides. The
  reference host pins them; a CDN host will not. Keep them out of `#[edge]`
  handlers.

The conformance suite runs each side twice and compares it with itself before
comparing lanes, so a handler that manages to be non-deterministic is reported
as that, not as a divergence.

### Typed path helpers

The path helper of an `#[edge]` route compiles for `wasm32-wasip1`. It uses
`autumn_edge::paths`, which encodes the same bytes as `autumn_web::paths`.
Collect the helpers with `autumn_edge::paths![]`:

```rust
use autumn_edge::paths::PathExt as _;

#[get("/greet/{name}")]
#[edge]
pub async fn greet(Path(name): Path<String>) -> String {
    format!("Hello, {name}!")
}

#[get("/link/{name}")]
#[edge]
pub async fn link(Path(name): Path<String>) -> String {
    paths::greet(&name).with_query("from", "link")
}

autumn_edge::paths![greet, link];
```

The helper of a plain route still calls `autumn_web`. Do not list it in an
edge-safe module's `paths![]`.

`autumn_edge::paths::PathExt` and `autumn_web::paths::PathExt` are two
traits. Do not import both in one module, or `.with_query` is ambiguous.

## The wire protocol (version 1)

Autumn ships an artifact and a protocol, not a vendor binding. The host and the
capsule talk NDJSON over the capsule's stdio: one JSON object per line,
`\n`-terminated, `op`-tagged. A CDN shim in any language can implement it from
this section alone.

```text
host → guest  {"op":"request","wire_version":1,"provided_capabilities":["kv"],
               "method":"GET","uri":"/x?y=z","headers":[["accept","text/html"]],"body_b64":""}
guest → host  {"op":"kv_get","key":"greeting"}
host → guest  {"op":"kv_value","value_b64":"aGk="}
guest → host  {"op":"response","status":200,"headers":[["content-type","text/plain"]],"body_b64":"aGk="}
guest → host  {"op":"fallthrough","reason":"unknown_route","detail":"no edge route matches /nope"}
```

The dialogue is request-scoped and half-duplex. The guest reads one `request`
frame, may interleave any number of `kv_get`/`kv_value` exchanges, and closes
the exchange with exactly one `response` **or** one `fallthrough`. The loop
repeats until stdin reaches EOF, so one process serves many requests.

- **Header names cross the wire lowercased and canonically sorted**, insertion
  order preserved within a repeated name.
- **Bodies are base64** so a binary response survives a line-oriented protocol.
- **`wire_version` mismatch is a `capsule_error` fallthrough.** A host and an
  artifact from different Autumn versions degrade to origin-serving rather than
  guessing.
- **Anything the capsule writes after its terminal frame is ignored.**

Two host implementations you can read top to bottom: `crates/autumn-edge/src/host.rs`
(Rust, wasmi) and `crates/autumn-edge/js/autumn-edge-host.mjs` (JavaScript,
web-standard). The conformance suite runs both and requires the same outcome.

## Security posture

- **Only allowlisted request headers reach a capsule.** The list is
  `autumn_edge::wire::ALLOWED_REQUEST_HEADERS`: content negotiation
  (`accept`, `accept-charset`, `accept-encoding`, `accept-language`),
  conditional requests (`if-match`, `if-none-match`, `if-modified-since`,
  `if-unmodified-since`, `if-range`, `range`), `cache-control` and
  `user-agent`. The host removes all other headers before it sends the request
  frame. The guest removes them again when it gets the frame, because a
  capsule cannot audit its host. The native mount of an `#[edge]` route uses
  the same list, so a `HeaderMap` handler sees the same headers on both lanes.
- **Why an allowlist.** `cookie` and `authorization` are not the only
  credentials. An identity-aware proxy adds its own bearer assertion, for
  example `cf-access-jwt-assertion`, `x-amzn-oidc-data`,
  `x-ms-client-principal` or `x-goog-iap-jwt-assertion`. A denylist cannot
  name all of them. A capsule can echo each header that it gets. Thus a header
  that is not on the list must not get to the capsule.
- **No session, no auth, no CSRF, no database.** Not "discouraged": absent from
  the dependency graph. A route that needs any of them cannot compile as an
  `#[edge]` route. A form on an edge page gets its CSRF token in the browser,
  from the origin (see [Theme and CSRF on an edge page](#theme-and-csrf-on-an-edge-page)).
- **No ambient authority.** A capsule imports only what the dialogue needs. The
  reference host provides `fd_read`/`fd_write` (stdio), `environ_*`,
  `random_get`, `proc_exit` and a few inert calls — and no `path_open`, no
  resolving `fd_prestat_*`, and no socket import. There is no filesystem and no
  network; the only way out is the dialogue. The conformance suite asserts the
  artifact's import list against that allowlist, so it stays true.
- **Bounded execution.** The reference host meters every request with a wasmi
  fuel budget (`autumn_edge::host::FUEL_BUDGET`, ~10⁹ instructions; host work for `fd_write`, including `kv_get`
  answers, also costs fuel): a capsule
  stuck in a loop becomes a `capsule_error` fallthrough — the origin serves the
  request — instead of a hung host. Unread host answers are capped at 64 MiB
  (`STDIN_BUDGET_BYTES`). More ends the request as a `capsule_error`.
  Any production shim should impose its own
  wall-clock or instruction limit the same way.
- **Fallthrough details never leak.** A declining response's body is a message
  for a developer; it is not forwarded, and neither is the sentinel header.
- **No cookies from the edge.** A handler response carrying `set-cookie` is
  declined at the wire (a `capsule_error` fallthrough): cookies are session
  state, sessions are origin-only, and a cached edge response with a cookie
  would smear one client's state across everyone behind the CDN.
- **The artifact is a program, not an asset.** `autumn build` never copies the
  `.wasm` into `dist/` or `static/`, and you should not either: publishing it as
  a static asset would serve your capsule to browsers instead of running it at
  the edge.

The artifact does embed panic-location strings from its dependencies, which
include the build machine's Cargo paths. If a hermetic artifact matters to you,
build with `--config 'profile.release.trim-paths="all"'`.

## Building and shipping

### `autumn build`

```sh
autumn build            # release: native binary, then the capsule
autumn build --edge     # force the capsule step in a debug build
autumn build --embed    # embedded binary, then the capsule
```

The edge step runs when the project has `#[edge]` routes and the build is a
release build (or `--edge` was passed). It is a second
`cargo build --target wasm32-wasip1 --release --bin edge-capsule` and it prints
what it produced:

```text
🍂 Edge capsule: 2 route(s) (greet, note) → target/wasm32-wasip1/release/edge-capsule.wasm (312 KB)
```

Detection is a source scan, not a compile: the CLI looks for `#[edge]`
attributes and `edge_routes![]` invocations under `src/`. A handler that is
marked but never registered is reported as a warning naming the function — the
one failure mode the type system cannot catch.

Before it compiles, `autumn build` names each `#[edge]` route that needs
something the edge cannot provide. The text is the same as doctor's
`edge_capabilities` check. The compiler then stops on the route:

```text
⚠ 1 #[edge] route(s) need what the edge cannot provide. The compiler stops on each one:
dashboard @ src/routes.rs:4: needs(db) is not an edge capability; takes `Db`, which needs a database
  Remove #[edge] from the route, or use only what the edge provides: GET, needs(kv) or needs(identity), ...
```

An app with `#[edge]` routes and no static routes builds without an error. The
capsule is the build's output. Thus the static renderer accepts an empty route
set.

`autumn build --embed` also builds the capsule, after the embedded binary.
The capsule build gets the app's `embed-assets` feature too, so a route gated
on that feature is in both lanes. The app must declare that feature. Keep
native-only dependencies out of it, or the capsule build fails. The capsule
does not compile `autumn-web`, so `autumn-web/embed-assets` does nothing there.

Before the capsule compiles, `autumn build` asks the origin binary for its
asset map and bakes it into the capsule (see
[Pages with autumn-ui](#pages-with-autumn-ui)). If the binary does not write
one in 60 seconds, the build warns and goes on; `EdgeAssets` routes then fall
through to the origin.

A build that makes a capsule checks for the `wasm32-wasip1` target before any
compile. If the target is missing, the build stops with the `rustup` hint. A
Docker builder image for an app with `#[edge]` routes needs
`rustup target add wasm32-wasip1` before `autumn build --embed`.

### `autumn doctor`

| Check | Result | When |
| --- | --- | --- |
| `edge_target` | **Fail** | the project has `#[edge]` routes and `wasm32-wasip1` is not installed — hinting ``Run `rustup target add wasm32-wasip1` `` |
| `edge_routes` | **Fail** | an `#[edge]` handler also carries an auth/rate guard or `#[intercept]` (the build would fail too; doctor catches it first) |
| `edge_routes` | **Warn** | a handler is marked but never registered with `edge_routes![]`, or `src/bin/edge-capsule.rs` is missing |
| `edge_capabilities` | **Warn** | an `#[edge]` route needs what the edge cannot provide: an unknown `needs(...)`, a write method (`#[post]`, …), a route kind the edge refuses (`#[static_get]`, `#[ws]`, …), an origin-only extractor (`Db`, `Session`, `Clock`, `Extension`, …), or `EdgeIdentity` without `needs(identity)` |

`edge_routes` and `edge_capabilities` report `handler @ file:line` for the
handler at fault; `edge_target` names the files that carry edge routes. All
three pass with "no `#[edge]` routes" on a project that has none.

`edge_capabilities` is a warning, not a failure. The scan is a best guess: it
reads names, not types, it reads a file that no `mod` declares, and it does
not resolve target cfgs. The compiler is the authority and stops every real
case (see "What an edge handler may use"), so `autumn build` fails on it.
`autumn doctor --strict` exits non-zero on the warning.

### Deploying

What you deploy is the artifact and a host for it. The host loads the
`.wasm`, speaks the NDJSON dialogue on stdio, answers `kv_get` from its own
replica, and forwards any `fallthrough` to your origin unchanged. Autumn ships
two hosts you can deploy, and you write neither:

| Host | Where it runs | How |
| --- | --- | --- |
| The JS edge host | a CDN: Cloudflare Workers, and any runtime with `WebAssembly` and the Fetch API | `autumn edge bundle` (below) |
| The edge node | a server you run near your users | `autumn edge serve` (below) |

Neither is a vendor binding (see
[ADR-0024](../adr/0024-web-standard-js-edge-host.md)): the JS host uses only
web-standard APIs, so no Autumn release waits on a CDN's SDK.

### Cloudflare Workers: `autumn edge bundle`

```sh
autumn build
autumn edge bundle --target cloudflare --origin https://origin.example.com
cd edge/cloudflare && npx wrangler deploy
```

```text
🍂 Edge bundle (cloudflare) in edge/cloudflare — capsule 312 KB
  wrote edge-capsule.wasm
  wrote autumn-edge-host.mjs
  wrote worker.mjs
  wrote .gitignore
  wrote wrangler.toml (yours to edit; later bundles keep it)
```

| File | What it is | Rewritten by each bundle |
| --- | --- | --- |
| `edge-capsule.wasm` | the capsule `autumn build` made | yes |
| `autumn-edge-host.mjs` | the JS edge host | yes |
| `worker.mjs` | the Worker entry: passes `env` to the host | yes |
| `wrangler.toml` | the Worker config: name, `ORIGIN_URL`, the KV or Durable Object binding | **no** — written once, then yours |

Commit `wrangler.toml`. The generated `.gitignore` keeps the other three out of
git.

Before it writes anything, the bundle checks the capsule's imports against what
the host provides and names any import it cannot link. Flags:

- `--origin URL`: the origin, written to `ORIGIN_URL` in a new
  `wrangler.toml`. A kept `wrangler.toml` keeps its own value.
- `--response-header 'NAME: VALUE'`: set a header on every edge response, for
  example a CORS policy that is the same for every route. Repeat it.
- `--probe-path PATH` / `--no-probe`: the Worker copies the origin's static
  security headers (and a CSP without a nonce) from two `GET`s of this path,
  once per isolate, as `autumn edge serve` does.
- `--name NAME`: the Worker name for a new `wrangler.toml`. Defaults to
  `<package>-edge`.
- `--out DIR`: defaults to `edge/cloudflare`.
- `--store kv|durable-object`, `--shard subdomain|single`, `--base-domain
  DOMAIN`: where `needs(kv)` routes read. See below.
- `--identity session`, `--session-cookie NAME`: with `--store
  durable-object`, where `needs(identity)` routes get their claims. See
  below.

**The `kv` capability is a KV namespace bound as `EDGE_KV`.** Without
the binding a `needs(kv)` route falls through to the origin.

```sh
npx wrangler kv namespace create EDGE_KV   # put the id in wrangler.toml
```

Workers KV has no publisher in Autumn. Write keys with `wrangler kv key put`
or the Cloudflare API; the capsule only reads.

#### A Durable Object store per tenant

`--store durable-object` binds the `kv` capability to a SQLite-backed Durable
Object instead, one per tenant, and adds a publish route the origin writes
through (ADR-0058).

```sh
autumn edge bundle --origin https://origin.example.com \
  --store durable-object --base-domain example.com
cd edge/cloudflare
npx wrangler secret put EDGE_PUBLISH_SECRET
npx wrangler deploy
```

- `--shard subdomain` (the default): the tenant is the first label before
  `--base-domain`, as `tenancy.source = "subdomain"` reads it at the
  origin. A tenant id follows the fleet's rule: `[a-z0-9_-]`, at most 128
  bytes. A request with no valid tenant falls through to the origin.
- `--shard single`: one object, `default`, for an app with no tenants.

The origin publishes with `autumn-plugin-cloudflare`'s `EdgePublisher`, or
any client that sends this request:

```text
POST /__autumn/edge/publish
x-autumn-edge-timestamp: <unix seconds>
x-autumn-edge-signature: v1=<hex HMAC-SHA256 of "<timestamp>.<body>">

{"shard":"acme","version":42,"entries":[{"key":"greeting","value_b64":"aGk="},{"key":"old","value_b64":null}]}
```

- A batch is written all or nothing.
- An entry older than the stored `version` of its key is skipped. An equal
  version writes again, so a retry is safe. A `null` value deletes the key.
- The Worker refuses a timestamp more than 300 s off, a bad signature, a body
  over 32 MiB, more than 1,000 entries, a key over 512 bytes and a value over
  7 MiB (Cloudflare caps a SQLite row at 8 MB). With no
  `EDGE_PUBLISH_SECRET`, it refuses every publish (404).
- The answer is `{"written": n, "stale": m}`. A 503 means the store did not
  take the batch: send it again.

#### Identity from the store

`--identity session` gives `needs(identity)` routes the claims of the
request's session, from a record that the origin publishes into the
tenant's object (ADR-0005, ADR-0058).

```sh
autumn edge bundle --origin https://origin.example.com \
  --store durable-object --base-domain example.com --identity session
```

- The record key is `session:<hex SHA-256 of the session id>`. Its value
  is JSON: `{"user_id": "...", "roles": ["..."], "expires_at": <unix
  seconds>}`. Publish only these claims.
- The Worker reads the session cookie (`--session-cookie`, default
  `autumn.sid`, as `session.cookie_name`), takes the id before the `.`, and
  reads the record from the request's shard.
- A live record gives the capsule `{user_id, roles}`. No cookie, no
  record, a bad record or `expires_at` in the past gives no identity, so a
  `needs(identity)` route falls through to the origin. A store failure
  also goes to the origin.
- Sign-out publishes `null` for the key. Publish it before the origin
  answers the sign-out request.
- Revocation publishes `null` too: "sign out everywhere else", a password
  change, or a scheduled account deletion. The digest in the tracked session
  row is the hash in the key. The generated auth code passes it to the session
  store. See [Revocation and session stores](./authentication.md#revocation-and-session-stores).
- The capsule never sees the cookie, the id or the record. Its `needs(kv)`
  reads miss every `session:` key. The Worker holds no signing key.

To publish the records from the origin, wrap your session store in
`EdgeSessionStore` from `autumn-plugin-cloudflare`. It publishes a record
when a session gets a user, and a tombstone at sign-out. Its
`revoke_digests` publishes the tombstones of a revocation. See that crate's
README, "Edge sign-in". Keep `expires_at` short: it limits how long a lost
tombstone can matter.

Choose by the data. An object lives in one location, near its first caller,
so a far read is slower than Workers KV. Use `kv` for global, read-mostly
data. Use `durable-object` for data per tenant, or data that must be fresh
right after a publish.

### The JS edge host

`autumn-edge-host.mjs` is one ES module with no dependencies. It is
`autumn_edge::host` and `autumn_edge::gateway` written for `WebAssembly` and
the Fetch API: the same WASI imports, the same dialogue, the same fixed clock
and entropy, the same checks on a capsule's answer, the same forwarding rules.
The edge-greeting suite's Tier J runs it and the reference host over the
corpus and 10,000 generated requests and requires the same outcome for each.
CI also runs the generated bundle in workerd, Cloudflare's runtime.

Use it directly when the Worker does more than serve the capsule, for example
a cron trigger or routes of its own. Pass a function as the origin, and your
own routes become the fallthrough target:

```js
import capsule from "./edge-capsule.wasm";
import { createEdgeGateway } from "./autumn-edge-host.mjs";

let gateway = null;

export default {
  async fetch(request, env) {
    gateway ??= createEdgeGateway({
      capsule,
      origin: (request) => myOwnRoutes(request, env), // or a URL string
      kv: env.STATUS_KV,                               // a Workers KV binding
      clientIp: (r) => r.headers.get("cf-connecting-ip"),
    });
    return gateway.fetch(request);
  },
  async scheduled(event, env, ctx) { /* … */ },
};
```

| Option | Meaning |
| --- | --- |
| `capsule` | a `WebAssembly.Module` (a Workers `.wasm` import), bytes, or a promise of either |
| `origin` | a base URL, or `(request) => Response` for an origin in the same Worker |
| `kv` | `(key) => value`, a `Map`, or a Workers KV binding; gives `kv` |
| `kvFor` | `(request) => KV source \| null`, per request in place of `kv`, for example `durableObjectKv(env.EDGE_STORE, tenant)`; `null` or a throw gives no `kv` |
| `preload` | KV keys to read before the first run |
| `identity` | `(request) => { user_id, roles } \| null`, after you verify the request, for example `sessionIdentity({ cookieName, sessionsFor })`; a throw goes to the origin |
| `responseHeaders` | `[[name, value]]` set on every edge response |
| `probeOrigin`, `probePath`, `probeTimeoutMs` | copy the origin's static security headers (URL origin only). Each probe `GET` may take 5 s by default; after a failed probe, edge responses go out without them for 30 s, then the gateway probes again |
| `clientIp` | `(request) => ip` for `x-forwarded-for` |
| `onLane` | `({ lane, reason, request, response }) => void`, for a log or a counter |

`gateway.handle(request)` returns `{ response, lane, reason }`, where `lane` is
`edge`, `fallthrough`, `origin_only` or `refused`. `gateway.fetch(request)`
returns the response only.

**KV reads are asynchronous; the capsule's are not.** The host answers
`kv_get` from a per-request snapshot. When the capsule asks for a key the
snapshot does not have, the host stops the instance, reads the key, and runs
the request again. Because the host fixes the clock and the entropy, the run
replays exactly. A request that reads N distinct keys costs N + 1 runs, and
more than 32 keys falls through. `preload` reads known keys before the first
run. A failed read is a miss.

**The gateway's own errors** (`400`, `501`, and `502` when a URL origin does
not answer) are the autumn-ui error page when the request's `Accept` names
`text/html`, and plain text otherwise, as on `autumn edge serve`. The page has
its CSS inline and loads no asset. A function origin makes its own errors.

What the Fetch API makes different from the Rust gateway:

- **No instruction budget.** JavaScript cannot meter a WebAssembly call. The
  platform's CPU limit (on Workers, the per-request CPU time) stops a runaway
  capsule.
- **Memory is checked after instantiation.** A capsule whose memory is over the
  256 MiB budget falls through, but the host cannot refuse each
  `memory.grow`; the platform's memory limit applies.
- **Compression outside Workers.** `fetch` decompresses a compressed origin
  answer. Workers compresses it again; on Node, Deno and Bun the gateway sends
  it uncompressed, without `content-encoding` and `content-length`.
- **WebSocket upgrades to a URL origin need Workers.** Only Workers' `fetch`
  forwards an upgrade handshake. Elsewhere the gateway answers such a request
  with `501`; use a function origin with the runtime's own upgrade API, or
  `autumn edge serve`, which tunnels upgrades.
- **Repeated request headers are joined.** `Headers` joins two `x-tag` lines
  into one `a, b` value before the capsule sees them. A header value with a
  non-ASCII character goes to the origin only.

### The reference gateway

`autumn_edge::gateway::EdgeGateway` (feature `host`) is the reference host's
specification as code. It puts a capsule in front of any origin `tower::Service`, for example
your app's `axum::Router`:

```rust
use std::sync::Arc;

use autumn_edge::gateway::{EdgeGateway, Lane};
use autumn_edge::host::EdgeArtifact;

let artifact = Arc::new(EdgeArtifact::from_bytes(&std::fs::read(wasm_path)?)?);
let gateway = EdgeGateway::new(artifact, origin_router)
    .with_kv(kv)                              // provide `kv`
    .with_response_headers(security_headers); // the origin's static security headers

let response = gateway.handle(request).await;
let lane = response.extensions().get::<Lane>(); // Edge, Fallthrough(reason), OriginOnly
```

What it does:

- It offers each `GET`/`HEAD` request to the capsule. The capsule gets no
  body, and only the headers in `ALLOWED_REQUEST_HEADERS`. Credentials and
  proxy assertions stay with the origin.
- When the capsule serves the request, it returns those bytes and does not
  ask the origin.
- When the capsule declines, it sends the **original** request (body and
  credentials included) to the origin and returns the origin's response
  unchanged. The fallthrough detail does not reach the client.
- It sends a write, an `upgrade` handshake (WebSocket), or a request with a
  header value that is not UTF-8, to the origin. It does not ask the
  capsule. The gateway checks for UTF-8 only in the headers that go to the
  capsule.
- It does not trust the capsule. A status outside 200-599, `set-cookie`, the
  fallthrough header, a hop-by-hop header, a body on 204/205/304, or a
  `content-length` that does not match the body is a `capsule_error`
  fallthrough.
- It attaches no identity. A `needs(identity)` route falls through with
  `missing_capability`.
- It records the lane in the response extensions, not in a header, so the
  bytes stay the origin's.

The capsule runs on the calling task, before `handle` returns. Thus a
`tower::timeout` layer around the gateway cannot stop it. Only the fuel budget
does. A production shim runs the capsule off the request thread and sets a
time limit.

### The edge node: `autumn edge serve`

The edge node is an HTTP server. It puts the capsule in front of your
origin. Run it on a server near your users. Keep the origin where it is.

```sh
autumn build
autumn edge serve --origin https://origin.example.com --listen 0.0.0.0:8787
```

```text
🍂 Edge node on http://0.0.0.0:8787 → origin https://origin.example.com (capsule target/wasm32-wasip1/release/edge-capsule.wasm, 312 KB; kv: off; 6 response header(s))
GET /greet/ada 200 edge 3.1ms
POST /feedback 200 origin (method_not_edge_eligible) 151.4ms
```

For each request, the node does these steps:

1. It gives a `GET` or `HEAD` to the capsule.
2. When the capsule serves it, the node sends that response.
3. When the capsule declines, the node sends the original request to the
   origin over HTTP. It sends the origin's response without change.
4. It writes one line: method, path (no query), status, lane, time.

| Option | Default | Use |
| --- | --- | --- |
| `--capsule` | `target/wasm32-wasip1/release/edge-capsule.wasm` | the artifact from `autumn build` |
| `--origin` | (required) | the origin base URL, with no user name or password; a path prefixes each forwarded path |
| `--listen` | `127.0.0.1:8787` | the address to listen on |
| `--kv` | off | a JSON file with one object of string values; it gives the `kv` capability |
| `--probe-path` | `/` | the origin path for the header requests at start |
| `--no-probe` | off | do not send the header requests |
| `--response-header` | none | add `name: value` to each edge response; repeat it |
| `--trusted-proxy` | none | an address or CIDR range whose `x-forwarded-*` headers the node keeps; repeat it |
| `--quiet` | off | no line for each request |

Rules:

- At start, the node sends `GET <probe-path>` to the origin two times. It
  copies each security and CSP header that has the same value in both
  responses. It sets these headers on each edge response. Autumn's security
  middleware sets them on every response, so one path shows them for all.
  It does not copy a CSP nonce.
- It does not copy CORS headers: they can differ per route. When the
  origin's CORS policy is the same for every route, set it with
  `--response-header`, for example
  `--response-header 'access-control-allow-origin: *'`.
- If the origin does not answer at start, the node does not start. Use
  `--no-probe` to start without the header requests.
- It does not follow redirects. It does not use `HTTP_PROXY` or
  `HTTPS_PROXY`.
- It removes hop-by-hop headers in both directions, also the ones a
  client names in `connection`, before the capsule gets the request.
- Both lanes see the origin's `host`. The public host is in
  `x-forwarded-host`.
- It sends an `upgrade` request (WebSocket) to the origin, never to the
  capsule. When the origin answers `101`, the node copies bytes both ways
  until one side closes.
- It sets the forwarded headers before the capsule and the origin get the
  request, so both lanes see the same values. It removes `forwarded`.
  - From a `--trusted-proxy` peer, it keeps `x-forwarded-host`, keeps an
    `x-forwarded-proto` of `http` and `https` tokens (for example
    `https, http`), and appends the peer to `x-forwarded-for`.
  - From any other peer, it is the first proxy: `x-forwarded-for` is the
    peer, `x-forwarded-host` is the request `host`, and
    `x-forwarded-proto` is `http`. It removes `x-real-ip`.
- Configure the origin to trust every proxy hop between it and the client:
  the node, and each `--trusted-proxy` in front of the node. The origin
  reads `x-forwarded-for` from the right and stops at the first address it
  does not trust:

  ```toml
  # autumn.toml on the ORIGIN
  [security.trusted_proxies]
  ranges = ["10.0.1.5/32",   # the edge node
            "10.0.2.0/24"]   # the TLS terminator in front of it
  ```

  If you trust only the node, the origin sees the terminator as the client.
  `trusted_hops` (the number of proxies) is the other option.
- It refuses a path with a `.` or `..` segment (also `%2e`) or a `\` with
  a `400`. An HTTP client resolves these segments, so the origin would get
  a different path.
- It streams request and response bodies to and from the origin.
- It runs each capsule on a blocking thread. At most one capsule for each
  CPU runs at the same time. Other `GET`s wait. Writes and upgrades do not
  wait.
- An origin that does not connect in 10 s, or stops sending for 60 s,
  gives a `502` (or a cut body).
- An error the node makes itself (`400`, `500`, `501`, `502`) is the
  autumn-ui error page when the request's `Accept` names `text/html`, and
  plain text otherwise. The page has its CSS inline and loads no asset.
- Without `--kv`, a `needs(kv)` route goes to the origin.
- It stops on Ctrl-C or SIGTERM. Open requests then have 10 s to finish.

The node serves plain HTTP. Put a TLS terminator or a load balancer in
front of it, and give its address with `--trusted-proxy`. When the origin
also trusts that address (see above), it sees the client's scheme and
address. That server also limits slow clients
and connection counts.

In Rust, the same node is `autumn_edge::node::EdgeNode` (feature `node`).

### Measuring TTFB: `autumn edge ttfb`

The success metric: for a distant client, the median TTFB at the edge node
is at least 50% lower than at the origin. No pair diverges. Run the probe
from a distant client:

```sh
autumn edge ttfb --edge https://edge.example.com --origin https://origin.example.com \
  --path /greet/ada --path /note/greeting --rounds 100
```

```text
TTFB: 200 request(s) per side

             median        p90
  edge           4.0 ms       5.6 ms
  origin       153.8 ms     155.0 ms

  reduction  97.4% (minimum 50.0%)
  divergences 0

✓ pass
```

The probe sends the same `GET`s to the edge node and to the origin. For
each path, it changes which side goes first on each round. On each origin
request it sets `x-forwarded-host` and `x-forwarded-proto` to the edge
node's host and scheme, as the node does. It cannot set the same
`x-forwarded-for`: only the node knows the address it sees. It compares
each pair with `conformance::compare`, without the hop-by-hop headers. One
divergence fails the run.

Give paths that the capsule serves. Three cases diverge by design:

- A `needs(kv)` route, when the node's `--kv` value is not the origin's.
  Edge KV is a replica. Its values can be old.
- A response that shows request headers, for example a debug error page.
  The origin gets `x-forwarded-*` from the node.
- A response with an absolute URL (`location`, a canonical link), when the
  origin trusts `x-forwarded-host`.

The probe sends no `Origin` header. Thus it does not check a CORS policy
that changes for each request `Origin`.

| Exit code | Meaning |
| --- | --- |
| 0 | zero divergence, and the reduction is at least `--min-reduction` (default 50) |
| 1 | a pair diverged, or the reduction is too small |
| 2 | the probe could not run (bad URL, a side does not answer) |

`--divergence-only` checks the bytes and not the reduction. Use it when the
client is near the origin.

## Proving it, in your own app

The `edge-greeting` example ships the harness this framework uses on itself, and
it is copyable. It drives one request corpus through four lanes — the native
edge lane, a real wasm artifact, the full origin app, and the gateway — and
compares them:

```sh
cargo test -p edge-greeting --test conformance -- --ignored --test-threads=1 --nocapture
```

```text
  Tier A — native edge lane vs wasm capsule

    happy path                                           served 200 (11 bytes)
    kv hit                                               served 200 (53 bytes)
    percent-encoded slash inside a segment               served 200 (15 bytes)
    duplicate query keys                                 served 200 (49 bytes)
    trailing slash                                       Fallthrough(UnknownRoute)
    write method                                         Fallthrough(MethodNotEdgeEligible)
    kv route without the kv capability                   Fallthrough(MissingCapability)
    panicking handler                                    trap → Fallthrough(CapsuleError)

  Tier B — origin app vs wasm capsule

    happy path                                           both 200 (11 bytes)
    kv hit                                               both 200 (53 bytes)
    write method                                         edge method_not_edge_eligible → origin 200
    panicking handler                                    edge capsule_error → origin 500
```

```text
  Tier C — gateway (capsule + origin) vs the lanes behind it

    happy path                                           Edge
    write method                                         Fallthrough(MethodNotEdgeEligible)
    panicking handler                                    Fallthrough(CapsuleError)

  Tier D — 10000 generated requests (seed 0x1790000000000001) in 41.1s

    Edge                                                 5903
    Fallthrough(MethodNotEdgeEligible)                   1968
    Fallthrough(MissingCapability)                       336
    Fallthrough(UnknownRoute)                            1793
```

Tier C puts `EdgeGateway` in front of the origin. For a served request, the
client must get the origin's bytes. For a declined request, the gateway must
return the origin's response unchanged.

Tier D sends 10,000 seeded requests through Tiers A to C. The requests include
unicode and invalid percent-encoding, repeated query keys, `HEAD`, writes,
credentials, and `kv` on and off. No request may diverge.

```text
  Tier E — edge node vs origin over HTTP (origin RTT simulated: 150ms)

    edge     median      3.9ms  p90      5.5ms  (60 requests)
    origin   median    153.7ms  p90    154.4ms  (60 requests)
    reduction 97.5%, divergences 0
    POST /feedback                                    origin 200
    GET  /no/such/route                               origin 404
```

Tier E runs the edge node over real HTTP. The origin is the full app. It
waits 150 ms before each response. The delay simulates the round trip from
a distant client, because CI cannot place a distant client. The median TTFB
at the edge node must be at least 50% lower, with zero divergence. The
access log must show the edge lane for each probed request. A fallthrough
over HTTP must return the origin's response. For the real metric, run
`autumn edge ttfb` from a distant client.

CI runs it on every push in the `edge-conformance` job. The same job runs the
real `autumn build --debug --edge` on the example and checks that the `.wasm`
exists. Then it starts the origin and `autumn edge serve`, runs
`autumn edge ttfb --divergence-only` against them, and checks that the
access log shows the edge lane for each probed path. It is not path-filtered:
byte-identity is a property of the whole framework, and a change to the router,
a middleware, a macro or a dependency is exactly what could break it.

## Limitations of the first slice

- **`GET`/`HEAD` only.** Writes stay at the origin, by design.
- **One capability: `kv`.** No database, no outbound HTTP, no storage.
- **No compression, no i18n locale prefix, no sessions** in the edge lane. The
  origin's middleware stack does not run there — the capsule serves exactly what
  the handler produced.
- **One bundle target: Cloudflare.** The JS host runs on Deno, Bun, Vercel
  and Netlify edge functions too; `autumn edge bundle` writes the entry and
  config for Workers only. Use the host directly elsewhere.
- **CI simulates the distance.** Tier E proves the speed-up against a
  simulated origin round trip. For your deployment, run `autumn edge ttfb`
  from a distant client.
- **One capsule per node.** The node does not reload the capsule. Restart it
  after `autumn build`.
- **No `OPTIONS *`.** The node answers the asterisk form with `501`. Its
  HTTP client cannot send it, and `OPTIONS /` is a different request.
- **The node adds `accept: */*`** to a forwarded request that has no
  `accept` header. The HTTP client does this.
- **The wire protocol and the host API are experimental.** They will change; the
  version field is there so a mismatch degrades safely instead of guessing.

## See also

- [`examples/edge-greeting`](../../examples/edge-greeting) — the worked example
  and its conformance suite
- [ADR-0011](../adr/0011-edge-capsule-read-lane.md) — why a separate crate, and
  what was rejected
- [ADR-0024](../adr/0024-web-standard-js-edge-host.md) — the JS edge host and
  `autumn edge bundle`
- [ADR-0004](../adr/0004-externalize-distributed-runtime-state.md) — the
  category-2 framing `EdgeKv` inherits
- [Conditional GET](conditional-get.md) — and `#[static_get]`, for pages that
  can be pre-rendered outright, which is cheaper than any capsule

## Authenticated edge routes

Identity is resolved on the host before capsule execution. Install a custom
`EdgeIdentityProvider` with `AppBuilder::with_edge_identity_provider`; return
`Ok(Some(EdgeIdentity))` only after authoritative verification, `Ok(None)` for
missing/invalid authentication, and a typed error for store or network failure.
Only normalized user and role claims cross the wire. Cookies, session ids and
maps, signing secrets, and backend credentials remain host-only.

A handler that takes `EdgeIdentity` must declare it — `#[edge(needs(identity))]`
— or the build fails. The declaration travels in the route's `needs` like
`kv`, and the capsule checks it *before dispatch*: a request whose frame carries
no identity falls through to origin with `missing_capability`, and not one
extractor or line of handler code runs. Unlike `kv`, `identity` is per request —
it counts as provided exactly when the host attached verified claims, whatever
the host lists in `provided_capabilities`. Identity infrastructure errors also
fall through to origin. See [ADR-0005](../adr/0005-edge-session-identity.md).

```rust
#[get("/me")]
#[edge(needs(identity))]
pub async fn whoami(identity: EdgeIdentity) -> String {
    identity.user_id().as_str().to_owned()
}
```
