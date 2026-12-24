# Admin Panel

Autumn ships a first-party `autumn-admin-plugin` that gives you a
server-rendered CRUD back-office at `/admin` (configurable). The
`autumn generate admin` command turns an existing `#[model]` into a
fully-wired `AdminModel` without hand-writing the adapter.

## From `autumn new` to a working admin page

You need Postgres and the `diesel` CLI. [Getting started](./getting-started.md#prerequisites)
shows how to install both.

### 1. Generate the model and its admin adapter

```bash
autumn new my-app
cd my-app
autumn generate scaffold Post title:String body:Text published:bool
autumn generate admin Post title:String body:Text published:bool
```

The last command writes:

```
src/admin/post.rs        # AdminModel implementation for Post
src/admin/mod.rs         # pub mod post;
tests/post_admin.rs      # smoke tests (anonymous reject + admin list + create)
```

### 2. Mount the panel and register the adapter

```bash
autumn plugin add autumn-admin-plugin
```

This command adds the dependency to `Cargo.toml` and mounts the plugin in
`src/main.rs`. It does not register your model. In `src/main.rs`, declare the
module at the top of the file:

```rust,ignore
mod admin;
```

Then change the mount to register the adapter:

```rust,ignore
.plugin(autumn_admin_plugin::AdminPlugin::new().register(admin::post::PostAdmin))
```

### 3. Give accounts a role

The panel opens only for a signed-in session that has `role = "admin"`.
Generate the accounts with a role:

```bash
autumn generate auth User --roles
```

`--roles` adds a nullable `role` column to `users`. Each sign-in copies it to
the session: password, email confirmation, password reset, "remember me", and
the ones that `--totp`, `--passkeys` and `--magic-link` add. No form sets the
role, so a visitor cannot sign up as an admin. With `--oauth`, you complete the
callback yourself; the example in `src/routes/oauth.rs` shows the role line.

If your app already has accounts from `autumn generate auth`, add the column
with `autumn generate migration AddRoleToUsers 'role:Option<String>'`, and add
it to `src/schema.rs` and the model. Then write the role next to **every**
`session.insert(state.auth_session_key(), …)`:

```rust,ignore
session.insert("role", user.role.as_deref().unwrap_or_default()).await;
```

A sign-in keeps the data that is already in the session. If you miss one, an
account can get the role of the account that used the browser before it. In
`establish_remember_login`, read the role from the table, or remove it with
`session.remove("role").await`.

### 4. Create the first admin

Point `autumn.toml` at your database:

```toml
[database]
primary_url = "postgres://localhost/my_app"
```

```bash
createdb my_app
autumn migrate
autumn dev
```

Sign up at `http://localhost:3000/signup`. In development the confirmation
mail goes to the terminal. Open the link in it to confirm the account. Then
make the account an admin:

```sql
UPDATE users SET role = 'admin' WHERE email = 'you@example.com';
```

Sign out and sign in again at `http://localhost:3000/login`, because the
session gets the role at sign-in. Then open
`http://localhost:3000/admin/posts`.

| Visitor | Answer from `/admin/posts` |
|---|---|
| Not signed in | `401` |
| Signed in, no role | `403` |
| Signed in as an admin | `200`, the post list |

The panel reads the role from the session, not from the `users` table. If you
take the role away from an account, its open sessions keep the role until they
end or the account signs in again. To delete the row in `user_sessions` is not
enough, because the panel does not read that table.

## What the generator produces

`autumn generate admin Post title:String body:Text published:bool` creates
`src/admin/post.rs` with a `PostAdmin` struct that implements every
`AdminModel` method:

| Operation | Admin UI action |
|-----------|----------------|
| `list`    | Paginated table with search, sort, and filters |
| `get`     | Detail / edit form pre-populated with the current values |
| `create`  | New record form |
| `update`  | Save changes to an existing record |
| `delete`  | Single-record delete |
| `execute_action` | Bulk-delete (default) — override for custom bulk actions |

Field types are mapped to admin widgets automatically:

| Field type         | Admin widget           | Default extras                   |
|--------------------|------------------------|----------------------------------|
| `String`           | Text input             | Searchable                       |
| `Text`             | Textarea               | Searchable, hidden from list     |
| `i32` / `i64`      | Number input           |                                  |
| `bool`             | Checkbox               | Filterable                       |
| `f32` / `f64`      | Number input           |                                  |
| `Uuid`             | Text input             | Read-only                        |
| `CivilDateTime` / `Timestamp` (or `NaiveDateTime` / `DateTime`) | Date-time picker | Read-only, optional. A required one with no default is set on create, then read-only |
| `Date`             | Date picker            |                                  |
| `Bytea`            | Hidden                 | Excluded from update             |

The `id` field is always hidden, read-only, and excluded from the list table.

## Customising generated field metadata

Pass flags after the field tokens to override individual field behaviour
**without editing generated internals**:

```bash
autumn generate admin Member \
  email:String \
  door_code:String \
  role:String \
  joined_at:DateTime \
  --password door_code \
  --select role=admin,editor,viewer
```

| Flag | Effect |
|------|--------|
| `--hidden FIELD` | Render as `AdminFieldKind::Hidden` (shown in detail, not editable) |
| `--readonly FIELD` | Add `.readonly()` — shown in all views, blocked from create/edit forms |
| `--password FIELD` | Render as `AdminFieldKind::Password` (write-only, never displayed) |
| `--select FIELD=val1,val2,...` | Render as a dropdown; labels are title-cased from values |
| `--exclude FIELD` | Omit the field from the generated adapter entirely |

Multiple flags of the same kind are repeatable:

```bash
autumn generate admin Post \
  title:String 'summary:Option<Text>' published:bool views:i64 \
  --readonly published \
  --readonly views \
  --exclude summary
```

### Required columns

An edit writes only the fields on the form. A read-only, hidden, excluded or
unlisted column keeps its stored value.

A create must supply every column that the model requires. `--readonly`,
`--hidden` and `--exclude` take a column off the create form too, so the
generator refuses them for a required column with no default. In the example
above, that means `views` needs `#[default]` on the model and a default in the
database. You can:

- Give the column a database default and mark the model field `#[default]`.
- Make the model field an `Option`.
- Keep the field on the create form only: leave the flag off, and add
  `.create_only()` to the field in the generated adapter.

An `Option` column and a `bool` column need no default. They become `NULL` and
`false`.

A required column that is not in the field list is not refused, but the create
form then answers with `missing field`. The command prints the names of these
columns. For example, `autumn generate admin User email:String` over the
`User` of `autumn generate auth` can edit accounts but not create them, because
the sign-up page sets the password.

## Search, filter, and sort

The generator derives sensible defaults:

- **Text (`String`)** — included in ILIKE full-text search.
- **Textarea (`Text`)** — searchable but hidden from the list table.
- **Boolean** — filterable with `true`/`false`/`yes`/`no`/`1`/`0`.
- Every field gets a sort arm in `apply_sort`; the default sort is by `id`.

To add custom search logic (compound queries, JSONB containment, etc.) edit
`apply_filters` in the generated file — it is ordinary user code.

## Security

The admin plugin enforces its own auth gate on **every route under `/admin`**:

```rust
AdminPlugin::new()   // the session must have role = "admin"
```

For another role, pass an owned string:
`AdminPlugin::new().require_role("staff".to_owned())`.

No route in `src/admin/` bypasses this check — the generated adapter only
handles the database work, not authentication. Anonymous requests get `401`
before any adapter method runs.

CSRF tokens are injected by the plugin into every state-changing form
(`POST /admin/{slug}`, `POST /admin/{slug}/{id}`, `DELETE /admin/{slug}/{id}`)
when the app enables CSRF protection. No changes to generated code are needed.

## Impersonation

Turn on "log in as this user" for the panel with one call:

```rust,ignore
use autumn_admin_plugin::AdminPlugin;
use autumn_web::auth::impersonation::ImpersonationGate;

AdminPlugin::new()
    .register(UserAdmin::default())
    .with_impersonation(ImpersonationGate::allow_roles(["admin"]))
```

That mounts two routes:

| Route | Guard |
|---|---|
| `POST /admin/impersonate` (body: `user_id`, optional `return_to`) | admin role + step-up (if enabled) + the gate |
| `POST /admin/impersonate/stop` | none — reverting must always work |

The revert route sits **outside** the role gate on purpose: while impersonating,
the session carries the target's role (usually none), so a gated revert would
trap the operator in the target's identity. It is self-gating — a session that
is not impersonating gets a `400` and nothing changes.

Every admin page renders a persistent banner naming both parties with a
one-click revert — but with the default `target_role` the impersonated session
carries no role, so the admin panel itself is closed to it. **The banner belongs
in your application's layout**, which is the surface an operator actually looks
at while impersonating a customer:

```rust,ignore
#[get("/")]
async fn home(State(state): State<AppState>, session: Session, csrf: CsrfToken) -> Markup {
    let banner = autumn_admin_plugin::impersonation_banner_for(
        &state, &session, "/admin", csrf.token(), "_csrf",
    ).await;
    html! {
        body {
            @if let Some(banner) = banner { (banner) }
            main { "…" }
        }
    }
}
```

Add `autumn_admin_plugin::IMPERSONATION_BANNER_CSS` to that layout's stylesheet;
the plugin's own pages already include it. To send the operator back to the page
they were on instead of to `/admin`, build the banner yourself and set a return
path: `ImpersonationBanner::new(state, "/admin", token, field).returning_to(path)`
— the revert route re-validates it as a same-origin relative path.

Impersonation also requires an audit sink: `begin_impersonation` refuses with
`500` when none is installed, and the plugin logs an error at startup so you
find out at boot rather than in front of a customer.

Without `with_impersonation` neither route is mounted, and the underlying
primitive default-denies — see the [authentication
guide](./authentication.md#impersonation-log-in-as-this-user) for what the swap
guarantees and refuses.

## Running the generated smoke tests

Three tests are generated in `tests/<snake>_admin.rs`:

| Test | What it checks |
|------|---------------|
| `anonymous_access_is_rejected` | `GET /admin/{plural}` without a session returns 302/401/403 |
| `list_loads_for_admin_user`    | With a valid admin session the list page returns 200 |
| `create_redirects_for_admin_user` | A POST with form data and an admin session returns 200/302/303 |

Run them against a live server:

```bash
AUTUMN_TEST_BASE_URL=http://localhost:3000 \
AUTUMN_TEST_ADMIN_SESSION=<your_session_cookie> \
cargo test post_admin
```

If your app enables CSRF in all profiles, configure `autumn.toml` to skip it
in the `test` profile or supply a valid token in the form body.

## `--dry-run` and `--force`

```bash
# Preview what would be created — nothing is written
autumn generate admin Post title:String --dry-run

# Overwrite existing src/admin/post.rs after customising the scaffold
autumn generate admin Post title:String --force
```

`--dry-run` lists every file and registration change then exits. `--force`
overwrites existing `Create` targets; idempotent `Modify` actions (like
`src/admin/mod.rs`) are always safe to re-run.

## Updating an existing adapter

The generator **creates, not updates**. If you add a column to the model
and want to reflect it in the admin adapter, re-run with `--force`:

```bash
autumn generate admin Post title:String body:Text published:bool featured:bool --force
```

Or edit `src/admin/post.rs` directly — it is ordinary user code.

## Example: blog admin

The `examples/blog` app uses `autumn-admin-plugin` with a hand-written
`PostAdmin` in `src/admin.rs`. Running the generator would produce an
equivalent file:

```bash
cd examples/blog
autumn generate admin Post \
  title:String \
  slug:String \
  body:Text \
  published:bool \
  created_at:DateTime \
  updated_at:DateTime \
  --readonly created_at \
  --readonly updated_at
```

Compare the generated output with `examples/blog/src/admin.rs` to see
the patterns the generator encodes automatically.
