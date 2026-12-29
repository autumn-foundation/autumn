# `autumn routes` — Route Inspection CLI

`autumn routes` prints every mounted route — method, path, handler name,
registration source, and active middleware — without starting the HTTP server
or connecting to a database.

## Quick start

```bash
# In a single-crate project
autumn routes

# In a Cargo workspace
autumn routes -p blog
```

Output (table format, sorted by path then method):

```
METHOD    PATH                        HANDLER                  SOURCE
DELETE    /admin/{id}                 delete_post              user
GET       /                           list_posts               user
GET       /about                      about                    user
GET       /actuator/health            actuator                 framework
GET       /actuator/info              actuator                 framework
GET       /actuator/metrics           actuator                 framework
GET       /admin                      admin_posts              user
GET       /admin/new                  new_post_form            user
GET       /admin/{id}/edit            edit_post_form           user
GET       /api/posts                  api_list_posts           user
GET       /backoffice/posts           backoffice_list_posts    plugin:autumn-admin
GET       /health                     health                   framework
GET       /posts/{slug}               show_post                user
POST      /admin                      create_post              user
POST      /api/posts                  api_create_post          user
```

## Options

| Flag | Description |
|------|-------------|
| `-p, --package <PKG>` | Workspace package to inspect |
| `[PREFIX]` | Show only routes whose path starts with PREFIX (positional shorthand for `--filter`) |
| `--filter <FILTER>` | Show only routes whose path starts with FILTER |
| `--method <METHOD,...>` | Restrict to one or more HTTP methods (comma-separated, e.g. `GET,POST`) |
| `--user-only` | Hide framework-internal routes (`/actuator/*`, probes, htmx assets) |
| `--format <FORMAT>` | Output format: `table` (default) or `json` |

## Filtering routes

### By path prefix

Positional shorthand:

```bash
autumn routes /api
```

Equivalent long form:

```bash
autumn routes --filter /api
```

### By HTTP method

```bash
autumn routes --method GET
autumn routes --method GET,POST
```

Filters are composable — prefix and method can be combined:

```bash
autumn routes /admin --method POST
```

### User routes only

Hide all framework-managed routes (health probes, actuator, htmx assets,
OpenAPI docs, dev live-reload):

```bash
autumn routes --user-only
```

`--user-only` keeps plugin routes (source `plugin:<name>`); it only strips
`framework` routes.

## JSON output

Emit machine-readable JSON for scripting, CI, or tooling integration:

```bash
autumn routes --format json
```

Each entry in the JSON array follows this schema:

```json
{
  "method": "GET",
  "path": "/api/posts",
  "handler": "api_list_posts",
  "source": "user",
  "middleware": []
}
```

`source` is one of:

| Value | Meaning |
|-------|---------|
| `"user"` | Registered directly by the application |
| `"plugin:<name>"` | Registered by a named Autumn plugin (e.g. `"plugin:autumn-admin"`) |
| `"framework"` | Registered by the Autumn framework itself |

## Mermaid output

Emit a Mermaid `flowchart` for pasting into Markdown docs that render Mermaid
(GitHub, most wikis):

```bash
autumn routes --format mermaid
```

Routes are grouped into one `subgraph` per `source` (`user`, `framework`,
`plugin:<name>`), titled with the source, each route a node labelled with its
method and path. An empty route table still prints a valid, empty `flowchart`.

## WebSocket routes

Routes registered with `#[ws]` appear with method `WS`:

```
WS    /ws/chat    chat_handler    user
```

## CI snapshot recipe

Capture a baseline and diff it on every pull request to catch unintended
route changes:

```bash
# Record a baseline (commit this file)
autumn routes --format json > routes-snapshot.json

# In CI — diff against the committed snapshot
autumn routes --format json > routes-current.json
diff routes-snapshot.json routes-current.json
```

Because rows are stable-sorted by path then method, `git diff` and `diff`
output is minimal and easy to review.

## Which routes are used?

The route table says what the app serves. The access log says what was asked
for. `autumn routes usage` joins the two:

```bash
autumn routes usage --log app.log
kubectl logs -l app=shop --tail=-1 | autumn routes usage --log -
```

```
🍂 Route usage: app.log (21 request(s), 2026-12-25T10:10:55Z to 2026-12-25T10:10:57Z)

   Routes with requests (2):
    requests  method  path         handler  last
          18  GET     /todos       list     2026-12-25T10:10:57Z
           1  GET     /todos/{id}  detail   2026-12-25T10:10:57Z

   No request in this log (1):
    method  path           handler
    POST    /todos/export  start_export

   ❌ Requested, but not in this build (1):
    requests  method  path         last
           2  GET     /todos.json  2026-12-25T10:10:56Z
```

- **No request in this log** names app and plugin routes to look at before you
  delete them. It is only as good as the log: use one that covers all replicas
  and a full business cycle. On Kubernetes, see
  [Read the log of every replica](kubernetes.md#read-the-log-of-every-replica).
- **Requested, but not in this build** is the pre-deploy check. Run it on the
  new code with the log of the running release. Each row is a route whose
  callers get an error after the deploy, and the command exits 2.

A route is not missing when another route takes its requests. A renamed
parameter (`/posts/{id}` to `/posts/{slug}`) is the same route, and the requests
of a removed `/posts/new` land on `/posts/{id}`. `HEAD` counts for the `GET`
route, a WebSocket handshake for the `WS` route, and `/en/posts` for `/posts`
when `[i18n] locale_prefix_enabled` is on.

| Flag | Description |
|------|-------------|
| `--log <FILE>` | The access log, JSON or text. `-` reads standard input |
| `--routes <FILE>` | Read the routes from an `autumn routes --format json` file, without a build |
| `--old-routes <FILE>` | The same listing from the release that wrote the log |
| `--ignore <PREFIX>` | Do not report missing routes under this path (repeatable) |
| `-p`, `--bin`, `--features`, `--all-features`, `--no-default-features`, `--release`, `--profile` | Select the build, as for `autumn routes audit` |

Some endpoints are in no listing: an MCP endpoint, the local blob store, and
every raw router from the [known limitations](#known-limitations). Their
requests look like requests for a missing route. Pass the
[snapshot](#ci-snapshot-recipe) of the release that wrote the log as
`--old-routes`. An endpoint that listing does not have either is then counted in
a note, not reported:

```bash
autumn routes usage --log app.log --old-routes routes-snapshot.json
```

The check compares route patterns, because the access log has no raw paths. It
does not see two rare changes:

- A new `POST /posts/new` next to `GET /posts/{id}` takes the path
  `/posts/new` from the `GET` route.
- A route moved into `.scoped(...)`, or made a `#[static_get]` page, loses its
  `/en/...` paths. The listing does not say which routes have them.

Use a listing without filters: a `--user-only` listing has no framework routes.

Exit codes:

| Code | Meaning |
|------|---------|
| `0` | Every requested route is in the build |
| `2` | At least one requested route is not in the build |
| `1` | The log or the routes could not be read, or the log has no access-log record |

The access log leaves out the paths in `log.access_log_exclude`. Your own routes
under them are listed as not known, not as unused. A page served from a
static build (`autumn build`) is logged without its route, so it is
counted as unmatched, and its route can show no request.

## How it works

`autumn routes` compiles your application in debug mode, then runs the
resulting binary with `AUTUMN_DUMP_ROUTES=1`. The binary detects this
variable during `AppBuilder::run()`, collects all registered routes (user,
plugin, and framework), serialises them to JSON, writes to stdout, and
exits 0 — without binding a TCP port, connecting to a database, or
running any startup hooks.

This means:

- **No running server required** — safe to run in CI or pre-deploy scripts.
- **No database needed** — routes are inspected before any pool is created.
- **Reflects real config** — framework route paths (e.g. custom actuator
  prefix) are read from `autumn.toml`, so the output mirrors production.
- **Plugin routes attributed** — routes registered by plugins show
  `source = "plugin:<name>"` rather than `"user"`.

## Known limitations

Routes added via `.merge(router)` or `.nest(prefix, router)` with a raw
`axum::Router` are **not included** in the listing. Axum provides no public API
to enumerate a router's registered routes. `autumn routes` prints a warning to
stderr when such routers are detected:

```
[autumn routes] warning: 1 raw router(s) added via .merge()/.nest() are not
enumerable and are omitted from this listing
```

If your application relies heavily on merged/nested raw routers, use `autumn
routes` output as a partial snapshot and supplement it with manual
documentation for those routes.

## See also

- [Route Auth Coverage — the Default-Deny Posture Model](route-auth-coverage.md)
  — the `audit` subcommand: default-deny classification, the three route
  kinds (`gated`, `public`, `framework`), and CI wiring.
- [Security Posture Manifest — Provenance Classes](security-posture-manifest.md)
  — how `autumn routes audit` tags each manifest dimension as `provable`,
  `declared`, or `runtime-only`.
