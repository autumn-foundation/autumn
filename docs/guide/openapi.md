# OpenAPI Spec Generation

Autumn derives an OpenAPI 3.1 document from the routes you already wrote. There
is no second source of truth: paths, path parameters, query structs, request
bodies, response bodies, tags, and security requirements all come from each
handler's signature and its route macro, so changing a handler's types changes
the spec in the same compile — provided the route macro sits outermost, since a
guard that expands first erases the type the generator would have read
([§3](#attribute-ordering-rules)). What a signature *cannot* express —
summaries, the success status code, custom tags — you add with
[`#[api_doc(...)]`](#3-enriching-operations-with-api_doc).

You add one builder call. Autumn mounts `GET /openapi.json` and a Swagger UI at
`/swagger-ui`, and regenerates the document on every request so
deprecation/sunset state never goes stale.

---

## 1. Turn it on

The spec types and the served endpoints live behind the `openapi` feature:

```toml
# Cargo.toml
[dependencies]
autumn-web = { version = "0.11", features = ["openapi"] }
```

Then hand `AppBuilder` an `OpenApiConfig`:

```rust
use autumn_web::openapi::OpenApiConfig;
use autumn_web::prelude::*;

#[get("/hello")]
async fn hello() -> &'static str { "hi" }

#[autumn_web::main]
async fn main() {
    autumn_web::app()
        .routes(routes![hello])
        .openapi(OpenApiConfig::new("My API", "1.0.0"))
        .run()
        .await;
}
```

That mounts two endpoints:

| Path | Serves |
|------|--------|
| `GET /openapi.json` | The generated OpenAPI 3.1 document (`application/json`) |
| `GET /swagger-ui` | A Swagger UI page pointed at the JSON above |

Nothing is mounted unless you call `.openapi(...)` — an app that never asks for
a spec never serves one.

The Swagger UI assets are **vendored and served same-origin** from beneath the
UI path (`/swagger-ui/swagger-ui.css`, `/swagger-ui/swagger-ui-bundle.js`,
`/swagger-ui/swagger-initializer.js`). There is no CDN fetch, so the page works
offline and under a strict CSP.

### Config surface

```rust
let config = OpenApiConfig::new("My API", "1.0.0")
    .description("Everything the mobile client talks to")
    // Move the JSON document.
    .openapi_json_path("/v3/api-docs")
    // Move the UI, or pass `None` to serve JSON only.
    .swagger_ui_path(Some("/docs".to_owned()));
```

Both paths must be **static**: non-empty, starting with `/`, with no `//`, no
`*` wildcard, and no `{…}` capture (balanced or not). `/tenants/{id}/docs` is
rejected with `InvalidOpenApiPath` at boot even though it looks like an
ordinary route path — the docs endpoints mount at one fixed location.

Also avoid a **colon-prefixed segment** (`/:spec`, axum 0.7's old capture
syntax). `validate_route_path` does not screen for it, but axum 0.8's
`Router::route` panics on it during assembly, so you get a startup crash rather
than a named error. The MCP mount-path validator *does* reject colon segments
for this exact reason; the OpenAPI one has not caught up.

They must also differ from each other and from
any `GET` route Autumn already owns. A conflict is a `RouterBuildError`
(`OpenApiPathCollision` / a duplicate-path error) raised **before** any router
is mounted, naming both sides — not a mid-boot panic. The check covers your
`routes![]` handlers, scoped groups, framework `GET`s (probes, actuator, htmx
assets, dev live-reload), and `AppBuilder::nest` prefixes. See
[route collision diagnostics](./getting-started.md#route-collision-diagnostics).

> **One exception: `AppBuilder::merge`.** Axum does not expose a raw merged
> router's route table, so Autumn cannot introspect it. Merging a router that
> serves `GET /openapi.json`, the Swagger UI path, or one of its asset paths
> gets you a startup **panic**, not a clean `RouterBuildError` — the pre-mount
> check logs a `tracing::warn!` saying it was skipped rather than failing. If
> you use `merge`, pick OpenAPI paths you know its handlers don't claim.

---

## 2. What Autumn infers from a handler

The route macros (`#[get]`, `#[post]`, `#[put]`, `#[patch]`, `#[delete]`) build
an `ApiDoc` at compile time from the path and the handler signature:

| Source | Becomes |
|--------|---------|
| Route path `/users/{id}` | An operation under that path, plus a required `path` parameter per `{...}` segment (typed `string`) |
| HTTP method | The `get`/`post`/`put`/`patch`/`delete` key of the path item |
| Handler function name | The default `operationId` |
| First non-parameter path segment | The default tag (`/api/articles` → `api`) |
| `Query<T>` argument | One optional query parameter per field of `T`, each styled for how it decodes (`form`/`explode` for a scalar or scalar array, `deepObject` for a nested object) — or, when `T`'s fields cannot be read, one opaque parameter for the whole struct with `style: form, explode: true` |
| `Json<T>` or `Valid<Json<T>>` argument | A required `application/json` request body referencing `T`'s schema |
| `Json<T>` return, including `Result<Json<T>, _>` / `AutumnResult<Json<T>>` and tuples like `(StatusCode, Json<T>)` | The success response body |
| `Vec<T>` in either position | `type: array` with `items` from `T` |
| `Option<T>` in either position | Nullable — `type: ["string", "null"]` for primitives, `oneOf: [{$ref}, {type: "null"}]` for refs |
| `String`/`str`, `bool`, `i8`–`i64`, `u8`–`u64`, `isize`/`usize`, `f32`/`f64` | Inline primitive schemas, never a `$ref`. **`i128`/`u128` are not in the list** — they fall through to a named `$ref` and land on the object placeholder |
| `Uuid`, `Timestamp`, `civil::Date`, `civil::DateTime`, `civil::Time`, `Decimal`, `SqliteUuid`, `SqliteDecimal` | Inline schema, never a `$ref`. `Uuid` has `format: uuid`. `Timestamp` has `date-time`. `civil::Date` has `date`. `civil::DateTime` and `civil::Time` have no `format`, because they carry no UTC offset; a `description` gives an example. `Decimal` is `string` with `format: decimal`, or `number` if serde writes a number. In a `New*` or `Update*` request schema, `Decimal` is `oneOf` string and number, because it reads both. The model's own read schema stays string. This holds for model fields and `#[derive(OpenApiSchema)]` fields, not for a bare `Json<Uuid>` |
| Anything else named | A `$ref` into `#/components/schemas/…` (see [§4](#4-component-schemas)) |

Only these shapes are recognized deliberately: an unknown wrapper type is left
alone rather than guessed at, because a wrong schema is worse than an absent
one. A handler returning `impl IntoResponse`, `Markup`, `Sse`, or a redirect
contributes an operation with no response body schema.

Several places where the generated document can describe a request the handler
will not accept. None of them fails the build:

> **An array-of-objects `Query<T>` field has no OpenAPI `style`.** A `Query<T>`
> with `#[derive(OpenApiSchema)]` documents one parameter per field. Each
> field's `style` matches how
> [`query_string`](https://docs.rs/autumn-web/latest/autumn_web/query_string/)
> decodes it: `form`/`explode` for a scalar or scalar-array field
> (`?tags=a&tags=b`); `deepObject` for a nested-object field
> (`?filter[status]=open`). Neither RFC 6570 nor OAS 3.x define a `style` for
> an **array of objects** (`?items[0][sku]=A-1`). That parameter carries no
> `style`, only a `description` naming the bracketed encoding a client must
> use. Document that encoding for external consumers, or take deeply
> structured input as a JSON body instead. MCP `tools/call` dispatch is not
> affected: it renders the bracketed form directly, regardless of what the
> OpenAPI document says.
>
> A `Query<T>` that does **not** derive `OpenApiSchema` still documents one
> opaque `style: form, explode: true` parameter for the whole struct — accurate
> only for scalar and scalar-array fields, same as before this per-field
> breakdown existed. Add the derive to get per-field accuracy.

> **A field's `required` is only accurate when `Query<T>` derives
> `OpenApiSchema`.** Then a non-`Option` field is correctly `required: true`.
> The whole-struct fallback parameter (an undecorated `T`) is always
> `required: false` regardless of `T`'s fields — a client that follows the
> spec and omits the query string entirely then gets a deserialization
> failure. Add the derive for accurate `required`, or say so in the
> operation's `description` when the query is in fact mandatory.

> **Path parameters are always untyped strings.** Every `{…}` segment is
> emitted as `type: string`; the generator never looks at the `Path<T>` in the
> signature. So `#[get("/users/{id}")]` with `Path<i64>` advertises a parameter
> that accepts `abc`, and extraction rejects it at request time. Note the
> constraint in the operation's `description` when it matters to callers.

> **Only the first `Query<T>` is documented.** `infer_query_params` stops at
> the first one it finds, so a handler taking `(Query<A>, Query<B>)` documents
> only `A` — fields that `B` requires are absent from the contract while
> extraction still demands them.

> **Catch-all routes do not survive the translation.** Axum's
> `#[get("/files/{*rest}")]` reaches the document with its path template
> unchanged and a path parameter literally named `*rest`. OpenAPI has no
> slash-spanning parameter, so a generated client cannot reliably call
> `/files/a/b`. (The MCP projection strips the `*`; the OpenAPI side does not.)
> Treat catch-all routes as undocumentable — `#[api_doc(hidden)]` if the noise
> matters.

### Two copies of `autumn-web`

The derive finds the `autumn-web` crate name by itself, even if you rename the
dependency. If one crate holds two copies of `autumn-web`, the derive cannot
choose one. Name the correct copy with a helper attribute. The derive path
selects the macro. The attribute selects the crate for the generated code:

```rust
#[derive(web_new::openapi::OpenApiSchema)]
#[openapi_schema(crate = "web_new")]
struct SearchParams { q: String }
```

Only `crate` is a valid argument. Any other argument is a compile error.

### A worked example

```rust
use autumn_web::openapi::OpenApiSchema;
use autumn_web::prelude::*;

#[derive(serde::Serialize, serde::Deserialize, OpenApiSchema)]
struct Article {
    id: i64,
    title: String,
    body: String,
    tags: Vec<String>,
}

#[derive(serde::Serialize, serde::Deserialize, OpenApiSchema)]
struct NewArticle {
    title: String,
    body: String,
    draft: Option<bool>,
}

#[derive(serde::Deserialize, OpenApiSchema)]
struct ArticleQuery {
    q: Option<String>,
    page: Option<i64>,
}

#[get("/api/articles")]
#[api_doc(summary = "List articles", tag = "articles")]
async fn list(_query: Query<ArticleQuery>) -> Json<Vec<Article>> { /* … */ }

#[post("/api/articles")]
#[api_doc(summary = "Create an article", tag = "articles", status = 201)]
async fn create(Json(body): Json<NewArticle>) -> (StatusCode, Json<Article>) { /* … */ }
```

`GET /openapi.json` then contains (abridged — the shared error responses of
[§5](#5-errors-the-shared-problemdetails-contract) are omitted here):

```jsonc
{
  "openapi": "3.1.0",
  "info": { "title": "Blog API", "version": "1.0.0" },
  "paths": {
    "/api/articles": {
      "get": {
        "operationId": "list",
        "summary": "List articles",
        "tags": ["articles"],
        "parameters": [
          {
            "name": "page",
            "in": "query",
            "required": false,
            "schema": { "oneOf": [{ "type": "integer" }, { "type": "null" }] },
            "style": "form",
            "explode": true
          },
          {
            "name": "q",
            "in": "query",
            "required": false,
            "schema": { "oneOf": [{ "type": "string" }, { "type": "null" }] },
            "style": "form",
            "explode": true
          }
        ],
        "responses": {
          "200": {
            "description": "OK",
            "content": {
              "application/json": {
                "schema": {
                  "type": "array",
                  "items": { "$ref": "#/components/schemas/Article" }
                }
              }
            }
          }
        }
      },
      "post": {
        "operationId": "create",
        "summary": "Create an article",
        "tags": ["articles"],
        "requestBody": {
          "required": true,
          "content": {
            "application/json": {
              "schema": { "$ref": "#/components/schemas/NewArticle" }
            }
          }
        },
        "responses": {
          "201": { "description": "Created", "content": { /* Article */ } }
        }
      }
    }
  }
}
```

> **Gotcha — the status code is not read from your return type.** A handler
> returning `(StatusCode::CREATED, Json<T>)` still documents `200` unless you
> write `#[api_doc(status = 201)]`. The tuple tells the generator *what* the
> body is, not which status carries it.

---

## 3. Enriching operations with `#[api_doc(...)]`

Everything a signature cannot express goes in `#[api_doc(...)]`:

| Key | Type | Effect |
|-----|------|--------|
| `summary` | string | One-line summary |
| `description` | string | Longer prose |
| `tag` | string | Single tag (replaces the path-segment default) |
| `tags` | `[string, …]` | Multiple tags |
| `operation_id` | string | Override the default (the function name) |
| `status` | integer | Success status code (default `200`) |
| `hidden` | flag / bool | Omit the route from the spec entirely |
| `mcp` | flag / bool | Also expose the endpoint as an MCP tool (`mcp = false` force-excludes) — see [the MCP guide](./mcp.md) |
| `stream` | flag / bool | Mark an `Sse`-returning MCP tool as streaming |
| `task` | flag / bool | Let an MCP tool return a task handle (MCP Tasks extension) — see [the MCP guide](./mcp.md) §6 |
| `core` | flag / bool | Mark a core MCP tool: a client loads it before any tool search — see [the MCP guide](./mcp.md#large-catalogs-core-tools-and-search) |

Unknown keys are a compile error naming the supported set, so a typo never
silently produces an undocumented operation.

```rust
#[get("/users/{id}")]
#[api_doc(
    summary = "Fetch a user by id",
    description = "Returns 404 when the id does not exist or the caller may not see it.",
    tags = ["users", "public"],
    operation_id = "getUserById",
)]
async fn get_user(Path(id): Path<i64>) -> AutumnResult<Json<User>> { /* … */ }
```

### Attribute ordering rules

- `#[api_doc]` may sit **above or below** `#[get]`/`#[post]`/`#[put]`/
  `#[delete]`/`#[patch]` — both orders work, including the fully-qualified
  `#[autumn_web::get(...)]` form.
- Put the **route macro outermost**, above `#[secured]`, `#[throttle]`,
  `#[step_up]`, and `#[authorize]`. Those guards rewrite the handler's return
  type to `Response` when they expand first, which erases the `Json<T>` the
  route macro needed to infer the response schema. Enforcement is correct
  either way; only the documented schema is lost.
- `#[static_get]` and `#[ws]` build their metadata directly and never read
  `#[api_doc(...)]` — an attribute attached to them is silently discarded, and
  `#[ws]` routes stay hidden from the spec.
- `#[api_doc]` above `#[oauth2_callback]` is dropped (that name is not in the
  route-attribute recognizer); put it below.

The full attribute-expansion story lives in
[macro transparency](./macro-transparency.md#api_doc).

---

## 4. Component schemas

A referenced type resolves to `#/components/schemas/<Key>` from one of four
sources, and the generator fills the document in this order:

1. **`OpenApiConfig::register_schema(key, json)`** — schemas you register
   explicitly, seeded first.
2. **Route-supplied schemas** — a route may carry a registration hook.
   `#[repository(api = "/api/…")]` uses one to document its generated list
   endpoint's pagination request (`PageRequest` / `CursorRequest`) and response
   envelope (`<Model>Page` / `<Model>CursorPage`).
3. **`#[model]`** — a model and its `New*` / `Update*` companions register
   themselves, so a handler taking `Json<NewBookmark>` or returning
   `Json<Bookmark>` documents real fields with no wiring at all.
4. **`#[derive(OpenApiSchema)]`** — the derive registers the type in the same
   compile-time inventory, and the generator back-fills any referenced type
   that nothing above already registered.

A referenced type that none of the four covers becomes the placeholder
`{"type": "object", "title": "<Key>"}`. The endpoint is still documented; only
its field list is missing — and `autumn openapi export`
([§11](#11-exporting-the-spec)) names every type in that state, so it is a
reported condition rather than a silent one.

> **A hand-written `impl OpenApiSchema` is still not a registration.** Sources 3
> and 4 work because the macro *also* submits a compile-time inventory entry;
> an impl you write yourself submits nothing, so the generator never finds it.
> Register those explicitly:
>
> ```rust
> use autumn_web::openapi::OpenApiSchema;
>
> OpenApiConfig::new("Bookmarks API", "1.0.0")
>     .register_schema("Report", <Report as OpenApiSchema>::schema())
> ```
>
> The key is the component key the `$ref` uses — the type's short name in the
> ordinary, no-collision case.

```rust
use autumn_web::openapi::OpenApiSchema;

#[derive(serde::Deserialize, OpenApiSchema)]
#[serde(rename_all = "camelCase")]
struct ReportQuery {
    from_date: String,      // documented as `fromDate`, required
    to_date: String,        // documented as `toDate`, required
    include_drafts: Option<bool>,  // `includeDrafts`, optional
}
```

The derive mirrors the schema `#[model]` builds: each named field becomes a
property, every non-`Option` field is `required`, `Vec<T>` becomes an array,
`Option<T>` becomes nullable, and a container `#[serde(rename_all = "…")]` or
field-level `#[serde(rename = "…")]` is honored so property names match the
wire format.

It also covers **enums whose variants are all unit variants**, which become the
closed string set serde puts on the wire:

```rust
#[derive(serde::Deserialize, OpenApiSchema)]
#[serde(rename_all = "snake_case")]
enum Status {
    Open,
    InProgress,      // "in_progress"
    #[serde(rename = "done!")]
    Closed,          // "done!"
    #[serde(skip)]
    Internal,        // omitted — never on the wire
}
```

```json
{ "type": "string", "enum": ["open", "in_progress", "done!"] }
```

A generated client turns that into a TypeScript string union or a Rust enum,
rather than the untyped blob a derive-less enum used to produce.

It rejects generic types, tuple structs, and enums with **data-carrying
variants** with a clear compile error — use a manual `impl OpenApiSchema` plus
`register_schema` for those. Data-carrying variants are refused rather than
guessed at because serde's representation for them depends on
`#[serde(tag/content/untagged)]`, so an inferred shape could confidently
advertise a contract the handler does not accept.

The derive handles these serde attributes:

| Attribute | Schema |
|---|---|
| `rename` / `rename_all` (symmetric) | The renamed property |
| `skip` | No property |
| `default` (field or container) | The property is not `required` |
| `skip_serializing_if` with a `default` | The property is not `required` |

It refuses, with a compile error, the attributes that one schema cannot
describe: `transparent`, `into`, `from`, `try_from`, `tag`, `untagged`,
`flatten`, `with`, `serialize_with`, `deserialize_with`, `alias`, a one-way
`skip_serializing` / `skip_deserializing`, a split `rename` / `rename_all`, and
`skip_serializing_if` without a `default`. Register the schema by hand for
those. A manual registration is only as accurate as the JSON you give it.
Nothing checks it against the type.

For a type you cannot annotate (a foreign type, or a payload whose JSON shape
differs from its Rust shape):

```rust
OpenApiConfig::new("My API", "1.0.0").register_schema(
    "Money",
    serde_json::json!({
        "type": "object",
        "required": ["amount_cents", "currency"],
        "properties": {
            "amount_cents": { "type": "integer" },
            "currency": { "type": "string", "minLength": 3, "maxLength": 3 },
        },
    }),
)
```

### Component keys and collisions

A schema's component key is its short type name (`Article`). When two
*different* types share that last segment — the classic `create::Args` versus
`update::Args` — Autumn qualifies each with the fewest trailing module segments
that disambiguate them (`create.Args`, `update.Args`), deterministically and
independently of link order. In the common no-collision case the key stays the
plain short name.

Nested `$ref`s inside a schema body are rewritten to those same keys — but only
where the `$ref` target is a **type identity** (the full `type_name`), which is
what `#[derive(OpenApiSchema)]` emits. A body you hand to `register_schema`
yourself is copied verbatim: its `$ref`s are matched against the identity graph,
find nothing, and stay as written. That is fine while a short key is
unambiguous, and wrong the moment it isn't — if `create::Args` and
`update::Args` collide, the real components become `create.Args` / `update.Args`
while your hand-written `#/components/schemas/Args` keeps pointing at a key
nothing defines. **In a manually registered schema, write the
collision-resolved key you actually want.**

### Request and response components

A type can have two wire shapes. `#[private]`, `#[classified]` and a hidden
`#[encrypted]` field are skipped on serialize only. As a result, a request has
these fields and a response does not. See
[ADR-0025](../adr/0025-direction-aware-openapi-schemas.md).

The generator picks the schema by position. A request body and a `Query<T>`
use the shape the type deserializes from. A response body uses the shape it
serializes to. A nested `$ref` has the position of the schema it is in. A
`$ref` in a schema you register always uses the response key.

| How the type is used | Components |
|---|---|
| In one position only | One, with the schema of that position |
| In both positions, one shape | One (`Widget`) |
| In both positions, two shapes | Two: `Widget` (response) and `WidgetRequest` |

When `WidgetRequest` is already a key, the request component is
`WidgetRequest-2`. Your own registrations keep their keys. When you register
the main key (`Widget`), both positions use your schema. MCP tool
`inputSchema` uses the request shape.

A `#[model]` with a field attribute `with`, `deserialize_with`, `flatten` or
`alias`, or a container attribute `from`, `try_from`, `transparent` or `tag`,
has no accurate request schema. Its request component is the opaque
placeholder. `autumn openapi export` names it, and `--strict` fails.

---

## 5. Errors: the shared `ProblemDetails` contract

Autumn returns [Problem Details](https://www.rfc-editor.org/rfc/rfc9457) bodies
(RFC 7807, obsoleted by RFC 9457) for errors, so every operation is documented
with the same error responses — `400`, `401`, `403`, `404`, `409`, `413`, `415`, `422`, `500`, and
`503` — each as `application/problem+json` with
`$ref: "#/components/schemas/ProblemDetails"`. That component is registered
once and describes the real payload: `type`, `title`, `status`, `detail`,
`instance`, `code` (matching `^autumn\.[a-z0-9_]+$`), `request_id`, and a
per-field `errors` array.

You do not declare these, and a generated client gets one error type for the
whole API rather than a bespoke shape per endpoint. They are only filled in for
status codes the operation does not already document, so an operation whose
success status is one of them (`#[api_doc(status = 409)]`, say) keeps your
declaration.

> **The contract covers framework errors, and the document does not say so.**
> `AutumnError` is what produces a `problem+json` body. A handler returning
> `Result<Json<T>, E>` for its own `E: IntoResponse` emits whatever `E` emits —
> plain text, a bespoke JSON shape, any media type — and nothing normalizes it
> on the way out. The route macro reads only the `Ok` side, so those ten
> responses are still advertised on that operation, and a generated client will
> try to parse your custom error as `ProblemDetails`. Return `AutumnError`
> (or convert into it) on any endpoint whose spec a client consumes.

---

## 6. Security schemes

An auth guard on the handler is what puts security requirements in the spec —
the generator never guesses from a path prefix.

| Handler | Documented as |
|---------|---------------|
| `#[secured]` or `#[secured("admin")]` | `SessionAuth` — an `apiKey` scheme in the session cookie |
| `#[secured(scopes = ["reports:read"])]` | `BearerAuth` — HTTP bearer, plus `x-required-scopes` |
| `#[secured("admin", scopes = ["reports:read"])]` | Both, in one requirement object (an AND) |
| `#[authorize(...)]` with no `#[secured]` | `SessionAuth`, with no roles or scopes — but see the warning below |
| No guard at all | No `security` entry; if no route in the app is guarded, no `securitySchemes` block at all |

> **`#[authorize]` alone does not require authentication.** The generator
> records `SessionAuth` for a policy-guarded route, but that is *documentation,
> not enforcement*. `PolicyContext` carries an **optional** `user_id`, and the
> authorize path simply asks `policy.can(...)` — so a policy that returns
> `true` admits an anonymous caller, and a service principal authorizes on its
> token scopes with no session user at all. If the endpoint must have an
> authenticated caller, say so with `#[secured]`; do not read the spec's
> `SessionAuth` entry as proof that it does.

The `SessionAuth` cookie name is taken from your app's live
`session.cookie_name` config, so a renamed cookie is reflected in the document
without touching the OpenApiConfig. Required scopes also surface in the
`x-required-scopes` vendor extension, which is machine-readable for gateway or
CI checks that OpenAPI's own model cannot express.

Roles from `#[secured("role")]` are *not* enumerated in the spec (OpenAPI has no
vocabulary for them); document them in a `description` when they matter to
callers. To audit which routes are protected, use
[`autumn routes audit`](./routes-cli.md) and the
[security posture manifest](./security-posture-manifest.md).

---

## 7. Versions, deprecations, and sunsets

Routes tagged with `api_version = "v1"` carry that version as an extra tag, and
the generator consults the `ApiVersion` lifecycle you registered on the builder:

- past `deprecated_at` (or `sunset_at`) → the operation is marked
  `"deprecated": true`;
- a version with a `sunset_at` → a documented `410 Gone` response
  (`application/problem+json`), unless the route sets `sunset_opt_out`.

Because the document is rebuilt per request against the app's clock, an
operation starts advertising itself as deprecated the moment its date passes —
no redeploy, no stale artifact. Full lifecycle mechanics live in
[API versioning](./api-versioning.md).

---

## 8. Scoped route groups

Routes mounted under `.scoped("/api/v2", layer, routes![…])` are documented at
their **effective** URL: the scope prefix is joined onto each path, and any
`{param}` declared in the prefix is merged into that operation's path
parameters ahead of the route's own. The spec always shows the URL a client
actually calls.

---

## 9. Choosing what appears

Every route in `routes![]` (and in a scoped group) lands in the spec —
including HTML page handlers, which show up as operations with no JSON body.
`#[ws]` handlers are the exception: they set `hidden` themselves and never
appear.

That includes **pre-rendered pages**. A `#[static_get]` handler belongs in
`routes![]` *and* in `static_routes![]` — the pre-renderer drives the real
router, so a page listed only in `static_routes![]` is never mounted and
cannot be rendered — and being in `routes![]` is what puts it in the spec.
`examples/blog` registers its about page both ways for exactly this reason.
Note that `#[static_get]` builds its metadata directly and ignores
`#[api_doc(...)]` entirely, so `#[api_doc(hidden)]` will **not** take a
pre-rendered page out of the document.

Three ways to shape what remains:

- `#[api_doc(hidden)]` on routes that are not part of the API contract
  (internal endpoints, ordinary `#[get]` HTML pages you would rather not
  advertise). As above, this does not work on a `#[static_get]` page — that
  attribute is ignored there.
- Tags: give your JSON endpoints an explicit `tag`, so the UI groups them apart
  from page routes that inherit a path-segment tag.
- Path layout: keeping the API under `/api/...` gives every endpoint the same
  default tag for free.

---

## 10. Production posture

The spec and the UI are unauthenticated by default. Decide deliberately whether
your API contract is public.

**Profile gate.** `[openapi]` in `autumn.toml` gates the endpoints per profile,
without touching code:

```toml
# autumn-prod.toml
[openapi]
enabled = false
```

With `enabled = false`, neither `/openapi.json` nor `/swagger-ui` is mounted
even though `.openapi(...)` is still in `main.rs` — so dev and staging keep
the UI while production serves nothing. The *path* the spec is served at always
comes from `OpenApiConfig::openapi_json_path` in code; the `[openapi] path` key
does not relocate the endpoint.

**Under multi-tenancy**, the docs endpoints are deliberately not auto-exempted
from tenant resolution (their mounted path is not visible to the config layer).
If the spec should be reachable without a tenant, list it explicitly:

```toml
[tenancy]
public_paths = ["/openapi.json", "/swagger-ui"]
```

Other levers worth combining: keep the endpoints internal at the proxy/network
layer, or serve JSON only (`swagger_ui_path(None)`) and ship the UI elsewhere.

---

## 11. Exporting the spec

### `autumn openapi export`

```bash
autumn openapi export --out openapi.json
```

This compiles the app and runs it in a dump mode that binds no port and opens no
database connection, then writes the document. It builds that document through
the same pair `/openapi.json` uses, so an exported spec and a served one cannot
drift.

| Flag | Effect |
|------|--------|
| *(none)* | Write the document to stdout |
| `--out <path>` | Write it to a file, creating parent directories |
| `--check <path>` | Re-export and compare against a committed copy; exit non-zero on drift |
| `--strict` | Also fail when any component schema is an opaque placeholder |
| `-p/--package`, `--bin` | Pick the target in a workspace |
| `--features`, `--all-features`, `--no-default-features` | Build the app under a specific feature set |

An app built without the `openapi` feature, or one that never called
`.openapi(...)`, gets an explicit error naming which of the two it is — not an
empty file.

### Generating a client

The exported document is what the standard generators consume, so a typed client
is one command away in either language:

```bash
autumn openapi export --out openapi.json

# TypeScript
npx openapi-typescript openapi.json -o src/api.d.ts

# Rust
cargo progenitor -i openapi.json -o ./client -n my-api-client
```

Autumn deliberately does **not** ship its own client emitters. The JSON-Schema
surface a correct generator has to handle — `oneOf`/`allOf`, discriminators,
nullability, recursive `$ref`s, reserved-word mangling — is a large permanent
maintenance burden that the existing tools already carry well. Autumn's job is
to hand them a spec worth generating from.

### Opaque schemas

Every export reports the component schemas that resolved to the
`{"type": "object", "title": "…"}` placeholder of [§4](#4-component-schemas),
naming the operations that reach them:

```text
⚠ 1 component schema(s) have no field-level type and export as an opaque object:
    ReportFilter ← GET /reports
```

These are the types a generated client can only see as `unknown` (TypeScript) or
`serde_json::Value` (Rust). Fix each by adding `#[derive(OpenApiSchema)]` to the
type or registering a schema by hand. `--strict` makes their presence a failure,
which is the setting to use when the spec drives codegen.

### In CI

```bash
autumn openapi export --check openapi.json --strict
```

`--check` compares parsed JSON rather than bytes, so reindenting the committed
file is not a failure — only a real contract change is. On drift it prints the
operations that were added, removed, or changed before failing, so the reason is
visible in the log without opening the diff.

Pair it with an OpenAPI-diff tool if you want to fail specifically on *breaking*
changes rather than all of them. Either gate only sees what the document
describes, which is why `--strict` belongs alongside it: a placeholder type has
no fields in the spec at all, so renaming or dropping one gives the diff nothing
to catch.

### At build time

`autumn build` (which runs the app with `AUTUMN_BUILD_STATIC=1`) also writes
`dist/openapi.json` and `dist/openapi.yaml` next to the pre-rendered pages when
`.openapi(...)` is configured — useful when you are publishing the spec
alongside a static site.

> **That path rides along with static generation.** `autumn build` bails out
> early — `No static routes registered. Nothing to build.` — before it reaches
> the OpenAPI writer, so an app with no `#[static_get]` routes gets no
> `dist/openapi.json` however `.openapi(...)` is configured. `autumn openapi
> export` has no such precondition; prefer it unless you specifically want the
> YAML sibling next to a static build.

### From a running app

```bash
curl -fsS http://127.0.0.1:3000/openapi.json > openapi.json
```

Equivalent output, when you already have the app running.

---

## 12. Testing the spec

`TestApp` mounts the docs endpoints the same way the real router does, so the
document is assertable in an ordinary integration test:

```rust
use autumn_web::openapi::OpenApiConfig;
use autumn_web::test::TestApp;

#[tokio::test]
async fn articles_are_documented() {
    let client = TestApp::new()
        .routes(routes![list, create])
        .openapi(OpenApiConfig::new("Blog API", "1.0.0"))
        .build();

    let response = client.get("/openapi.json").send().await;
    response.assert_ok();

    let spec: serde_json::Value = response.json();
    assert_eq!(spec["openapi"], "3.1.0");
    assert_eq!(
        spec["paths"]["/api/articles"]["post"]["responses"]["201"]["description"],
        "Created",
    );
    // No schema silently degraded to the placeholder:
    assert!(spec["components"]["schemas"]["NewArticle"]["properties"]["title"].is_object());
}
```

For a spec-shaped assertion without booting a router, `generate_spec(&config,
&docs)` builds the document from `ApiDoc` values directly — that is how
Autumn's own [`openapi` integration
tests](../../crates/autumn-web/tests/integration/openapi.rs) work.

---

## 13. The same metadata powers MCP

The `mcp` feature implies `openapi` and derives its tool catalog from the very
same `ApiDoc` values, through the same schema-resolution rules and the same
component keys. Tag a handler `#[api_doc(mcp)]`, call `mount_mcp("/mcp")`, and
an agent gets a typed tool whose `inputSchema` is derived from the same typed
contract the OpenAPI operation is. See
[Exposing your API as MCP tools](./mcp.md).

> **One shape doesn't survive the projection.** A tool's arguments are a single
> flat object: path parameters by name, plus the reserved keys `query` and
> `body` for the `Query<T>` extractor and the JSON body. A route whose *path
> parameter* is itself named `query` or `body` — `/items/{body}` with a
> `Json<T>` — loses that property to the reserved key, and the tool cannot
> rebuild the URL. The OpenAPI operation is still correct; only the MCP tool is
> unusable. Rename the path parameter if you expose such a route as a tool.

---

## Troubleshooting

| Symptom | Cause |
|---------|-------|
| A schema shows as `{"type": "object", "title": "X"}` | Nothing registered it — add `#[derive(OpenApiSchema)]`, or `register_schema` for a hand-written impl ([§4](#4-component-schemas)). `autumn openapi export` lists every type in this state ([§11](#11-exporting-the-spec)) |
| A response body disappeared after adding `#[throttle]` / `#[secured]` | Guard expanded outermost and rewrote the return type — move the route macro above it |
| `#[api_doc]` had no effect | It is on a `#[static_get]`/`#[ws]` handler, above `#[oauth2_callback]`, or on a function with no route macro at all |
| The success status is `200` on a `201`-returning handler | Add `#[api_doc(status = 201)]` |
| Boot fails with an OpenAPI path collision | `openapi_json_path`/`swagger_ui_path` equals another `GET` route or each other |
| Startup *panics* on a duplicate route instead of erroring cleanly | The colliding handler came from `AppBuilder::merge`, which the pre-mount check cannot inspect ([§1](#1-turn-it-on)) |
| `/openapi.json` 404s in production | `[openapi] enabled = false` in that profile, or `.openapi(...)` was never called |
| `autumn build` wrote no `dist/openapi.json` | It printed `No static routes registered` and exited first — the export rides along with static generation ([§11](#11-exporting-the-spec)) |
| `autumn openapi export` says there is no spec to export | The app was built without the `openapi` feature, or never called `.openapi(...)` — the message names which ([§11](#11-exporting-the-spec)) |
| A query struct documents one opaque `object` parameter instead of one per field | `Query<T>` does not derive `OpenApiSchema`, so its fields cannot be read — add the derive ([§2](#2-what-autumn-infers-from-a-handler)) |

---

## Where to go next

- [Exposing your API as MCP tools](./mcp.md) — the same metadata, projected for
  agents.
- [API versioning](./api-versioning.md) — `ApiVersion` lifecycles, deprecation
  and sunset headers, and the `410` documentation above.
- [Routes CLI](./routes-cli.md) and the
  [security posture manifest](./security-posture-manifest.md) — auditing which
  routes exist and which are protected.
- [Authentication](./authentication.md) and
  [authorization](./authorization.md) — what `#[secured]` documents in the spec
  actually enforces.
- [Macro transparency](./macro-transparency.md#api_doc) — the exact expansion,
  ordering rules, and generated `ApiDoc` literal.
- [Repositories](./repositories.md) — `#[repository(api = "/api/…")]` generates
  documented CRUD endpoints; see `examples/bookmarks` for a runnable app that
  serves its own spec.
- Rustdoc: [`autumn_web::openapi`](../../crates/autumn-web/src/openapi.rs).
