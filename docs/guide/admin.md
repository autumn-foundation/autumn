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
`autumn generate auth` makes the accounts, but it does not write a role. Add
the role yourself:

```bash
autumn generate auth User
autumn generate migration AddRoleToUsers 'role:Option<String>'
```

Add the column at the end of the `users` table in `src/schema.rs`:

```rust,ignore
role -> Nullable<Text>,
```

Add the field at the end of `User` in `src/models/user.rs`. `#[default]` keeps
it out of `NewUser`, so a sign-up form cannot set it:

```rust,ignore
#[default]
pub role: Option<String>,
```

The test module in that file builds a `User` by hand. Add the field there too:

```rust,ignore
role: None,
```

In `src/routes/auth.rs`, put the role in the session. Add this line after
**each** `session.insert(state.auth_session_key(), …)` line. There are three:
login, password reset and email confirmation.

```rust,ignore
session.insert("role", user.role.as_deref().unwrap_or_default()).await;
```

A sign-in keeps the data that is already in the session. If you miss one of
the three, an account can get the role of the account that used the browser
before it.

A "remember me" cookie also restores a sign-in. Remove the role there, before
the `session.insert(auth_session_key, …)` line in `establish_remember_login`.
An admin who comes back with that cookie must then sign in again to open the
panel:

```rust,ignore
session.remove("role").await;
```

If you generate auth with `--totp`, `--passkeys`, `--magic-link` or `--oauth`,
more places sign a user in. Search `src/routes/` for `auth_session_key()` and
set the role at each `insert`. At each `remove`, remove the role.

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
| `CivilDateTime` / `Timestamp` (or `NaiveDateTime` / `DateTime`) | Date-time picker | Read-only, optional |
| `Date`             | Date picker            |                                  |
| `Bytea`            | Hidden                 | Excluded from update             |

The `id` field is always hidden, read-only, and excluded from the list table.

## Customising generated field metadata

Pass flags after the field tokens to override individual field behaviour
**without editing generated internals**:

```bash
autumn generate admin User \
  email:String \
  password_hash:String \
  role:String \
  created_at:DateTime \
  --password password_hash \
  --exclude password_hash \
  --select role=admin,editor,viewer \
  --readonly created_at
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
autumn generate admin Post title:String slug:String body:Text published:bool \
  --readonly slug \
  --readonly published \
  --exclude body
```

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
  --readonly slug \
  --readonly created_at \
  --readonly updated_at
```

Compare the generated output with `examples/blog/src/admin.rs` to see
the patterns the generator encodes automatically.
