# Autumn Edge Capsule Example

One app, two substrates. The same handler source serves from the origin binary
and from a portable `wasm32-wasip1` **edge capsule** a CDN can run — and a
conformance suite proves the two answer byte-identically.

Issue [#1790](https://github.com/autumn-foundation/autumn/issues/1790); the
narrative is `docs/guide/edge.md`, the design record is
`docs/adr/0011-edge-capsule-read-lane.md`.

## What it demonstrates

| Feature | Where | What it does |
|---------|-------|--------------|
| `#[edge]` | `src/handlers.rs` | Marks a `GET` route as edge-eligible; refuses anything the edge cannot serve at compile time |
| `#[edge(needs(kv))]` | `src/handlers.rs` | Declares a platform seam the host must mediate, checked *before* dispatch |
| `edge_routes![]` | `src/handlers.rs` | Collects the edge lane's route table, mirroring `routes![]` |
| `autumn_edge::serve` | `src/bin/edge-capsule.rs` | The whole of a capsule's `main`: three lines |
| `EdgeCache` | `src/handlers.rs` | One extractor, two implementations — the app's cache at the origin, a host round trip at the edge |
| `AppBuilder::with_edge_kv` | `src/main.rs` | Puts a store behind that seam at the origin |
| Origin-only code | `src/origin.rs` | A `POST` route the edge declines and the origin answers, with no glue |
| Conformance | `tests/conformance.rs` | Runs one request corpus through the native lane, a real wasm artifact, the full origin app, and a gateway |
| `EdgeGateway` | `tests/conformance.rs` | The capsule in front of the origin: a declined request goes to the origin unchanged |
| `autumn edge serve` / `EdgeNode` | `tests/conformance.rs` | The edge node over real HTTP; Tier E measures TTFB |
| The JS edge host | `tests/conformance.rs` | Tier J: `crates/autumn-edge/js` runs the capsule to the reference host's outcome for every request |
| `autumn edge bundle` | below | A Cloudflare Worker from this capsule; CI runs it in workerd |

The module split is the whole trick:

```
src/handlers.rs   compiles for BOTH targets — only #[edge] GET routes live here
src/origin.rs     #[cfg(not(target_arch = "wasm32"))] — anything autumn-web offers
src/main.rs       the origin binary: mounts both
src/bin/edge-capsule.rs   the capsule: mounts handlers.rs only
```

## Prerequisites

- Rust 1.97.0+
- The WASI target, for building or testing the capsule:

  ```bash
  rustup target add wasm32-wasip1
  ```

No database, no external services, and no wasm runtime to install — the
conformance suite embeds a pure-Rust interpreter.

## Quick start

From the **workspace root**:

```bash
cargo run -p edge-greeting
```

The origin starts on `http://localhost:3000` and serves everything, edge routes
included.

### Prove it works

```bash
curl http://localhost:3000/greet/ada
# => Hello, ada!

curl http://localhost:3000/note/greeting
# => greeting: the origin published this note to the edge

curl "http://localhost:3000/stats?tag=one&tag=two"
# => routes=7 tags=[tag=one tag=two] ratio=0.666667

curl -X POST http://localhost:3000/feedback -d 'nice'
# => Thanks — the origin recorded 4 byte(s) of feedback.
```

## Building the capsule

`autumn build` emits the capsule alongside the native binary whenever the app
has `#[edge]` routes — one invocation, one codebase:

```bash
autumn build            # release build: native binary + edge capsule
autumn build --edge     # force the edge step in a debug build
```

```text
🍂 Edge capsule: 5 route(s) (greet, note, stats, count, boom) → target/wasm32-wasip1/release/edge-capsule.wasm (553 KB)
```

This app registers no `#[static_get]` routes. The static-render step reports
"No static routes registered", and `autumn build` exits 0: the capsule is the
build's output.

The equivalent by hand, which is exactly what the CLI runs:

```bash
cargo build -p edge-greeting --target wasm32-wasip1 --release --bin edge-capsule
ls -la target/wasm32-wasip1/release/edge-capsule.wasm
```

The artifact is **never** copied into `dist/` or `static/`. It is not an asset a
browser fetches; it is a program the CDN runs.

## Running the edge node

Start the origin, then the edge node in front of it. From this directory:

```bash
cargo run -p edge-greeting &                     # the origin, on :3000
autumn edge serve \
  --capsule ../../target/wasm32-wasip1/release/edge-capsule.wasm \
  --origin http://127.0.0.1:3000 \
  --response-header 'access-control-allow-origin: *' &   # the edge node, on :8787

curl http://127.0.0.1:8787/greet/ada             # served by the capsule
curl -X POST http://127.0.0.1:8787/feedback -d x # sent to the origin
```

The dev profile of the origin allows every CORS origin. The node does not
copy CORS headers, so the command sets the same one.

The node writes one line for each request, with the lane:

```text
GET /greet/ada 200 edge 3.1ms
POST /feedback 200 origin (method_not_edge_eligible) 4.1ms
```

Compare the bytes of both sides:

```bash
autumn edge ttfb --divergence-only --edge http://127.0.0.1:8787 \
  --origin http://127.0.0.1:3000 --path /greet/ada --path '/stats?tag=a'
```

On one machine there is no distance, so the edge is not faster. Run
`autumn edge ttfb` without `--divergence-only` from a client far from the
origin to measure the speed-up.

## Running it in a Cloudflare Worker

`autumn edge bundle` writes a Worker for this capsule. `wrangler dev` runs it
locally in workerd, Cloudflare's runtime, in front of the same origin:

```bash
cargo run -p edge-greeting &                     # the origin, on :3000
autumn edge bundle \
  --capsule ../../target/wasm32-wasip1/release/edge-capsule.wasm \
  --origin http://127.0.0.1:3000 \
  --response-header 'access-control-allow-origin: *'
cd edge/cloudflare && npx wrangler dev --port 8788

curl http://127.0.0.1:8788/greet/ada             # served by the capsule, in the Worker
curl -X POST http://127.0.0.1:8788/feedback -d x # sent to the origin
```

`npx wrangler deploy` deploys the same directory. Bind a KV namespace as
`EDGE_KV` in `wrangler.toml` to give `/note/{key}` its store; without
one, `/note/{key}` falls through to the origin.

## Running the conformance suite

This is the interesting part. Every test builds a real capsule from these
sources and compares it against both the native edge lane and the full origin
app over a shared request corpus — percent-encoding, `%2F` inside a segment,
trailing slashes, repeated query keys, float and integer rendering, a stripped
credential and proxy assertion, and each of the four ways the edge can decline.

Three more tiers follow. The gateway tier puts the capsule in front of the
origin and checks that the client gets the origin's bytes from either lane.
The generated tier sends 10,000 seeded requests through every lane and
requires zero divergence. The edge node tier runs the node over real HTTP
against an origin that waits 150 ms, and requires an at least 50% lower
median TTFB.

```bash
cargo test -p edge-greeting --test conformance -- --ignored --test-threads=1 --nocapture
```

The tests are `#[ignore]`d because they need the `wasm32-wasip1` target; CI runs
them in the dedicated `edge-conformance` job. `--test-threads=1` is required:
the suite installs a panic hook around the deliberately-panicking `/boom`
handler, and a panic hook is process-global.

## Available routes

| Method | Path | Lane | Response |
|--------|------|------|----------|
| GET | `/greet/{name}` | edge + origin | `Hello, <name>!` plus an `x-greeting-lane` header |
| GET | `/note/{key}` | edge (`needs(kv)`) + origin | the cached note, or a miss message |
| GET | `/stats` | edge + origin | route count, the query tags in order, a formatted float |
| GET | `/stats/count` | edge + origin | a bare `usize` |
| GET | `/whoami` | edge + origin | which credential or proxy-assertion headers the handler sees (none, on both lanes) |
| GET | `/link/{name}` | edge + origin | a link from the typed path helper `paths::greet`, with a query |
| GET | `/boom` | edge + origin | panics on purpose: a trap at the edge, a 500 at the origin |
| POST | `/feedback` | origin only | the write path — declined at the edge with `method_not_edge_eligible` |
