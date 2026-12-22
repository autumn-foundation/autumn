# ADR 0059: One Database per Test, Copied from a Migrated Template

- Status: Accepted
- Date: 2026-12-17
- Deciders: Autumn maintainers
- Tags: testing, postgres, sqlite

## Context

`TestDb::shared()` gives one Postgres database to every test in a binary.
`cargo test` runs tests in parallel, so tests write to the same tables. A test
can pass or fail because of what ran beside it. `TestDb::new()` is isolated,
but it starts a container per test, which takes seconds.

## Decision

`TestDb::isolated(&MIGRATIONS)` returns an `IsolatedDb`.

```mermaid
sequenceDiagram
    participant T as Test
    participant D as TestDb (shared container)
    participant P as Postgres
    T->>D: isolated(&MIGRATIONS)
    alt first call on this server
        D->>P: drop every autumn_test_* database
    end
    alt first call for this migration list
        D->>P: CREATE DATABASE autumn_test_template_<hash>
        D->>P: run the migrations, then close the session
    end
    D->>P: CREATE DATABASE autumn_test_<n> TEMPLATE autumn_test_template_<hash>
    D-->>T: IsolatedDb (pool, url, name)
    T->>T: drop the handle
    T->>P: DROP DATABASE … WITH (FORCE)
```

- The template name is a hash of the migration names. Lists with different
  migration names get different templates.
- The drop runs on the `TestDb` pool runtime. `Drop` waits for it, for at most
  30 seconds. `WITH (FORCE)` ends the sessions first.
- The image is `postgres:16-alpine`, the major version that the CI and compose
  files of a generated app use. The testcontainers default, Postgres 11,
  refuses the generated column of a searchable model (#4102).
- `TestApp::with_isolated_db` keeps the handle in the client.
- On SQLite, `isolated` makes a new temp file and runs the migrations.

## Alternatives

- **One schema per test.** Migrations that name `public` break.
- **Transaction per test, never committed.** It exists as
  `with_transactional_db`. Code that opens its own connection, `LISTEN/NOTIFY`
  and advisory locks do not work in it. The guide documents it as the cheaper
  opt-in.
- **Container per test.** Isolated, but slow.

## Consequences

- Parallel database tests do not share rows.
- Two lists with the same migration names but other SQL share a template.
- A crash leaves databases behind. `TestDb` starts a new container for each
  run, so this matters only when a later run uses the same server. Its first
  call drops them.
