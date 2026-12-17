# ADR 0059: Secret Digest Types

- Status: Accepted
- Date: 2026-12-17
- Deciders: Autumn maintainers
- Tags: auth, security, model, breaking-change

## Context

`autumn generate auth` wrote password and token digests as plain `String`
fields of a `#[model]`. `#[model]` derives `Serialize`, so `Json(user)` or
`tracing::info!(?user)` sent a digest to a client or a log. A leaked bcrypt
digest can be cracked offline. A leaked token digest can be matched against a
guessed token. `#[private]` existed, but nothing made a field use it.

## Decision

1. `autumn_web::auth` has two secret types: `PasswordDigest` (bcrypt) and
   `TokenDigest` (one-time and session tokens). They have no `Serialize`,
   `Display`, `AsRef<str>` or `Deref`. `Debug` prints `<redacted>`. They map
   `Text` on Postgres and SQLite. `expose_secret()` is the only way to read
   the value.
2. `#[model]` fails the build on a field of one of these types that is not
   `#[private]` (or `#[serde(skip)]`/`#[serde(skip_serializing)]`). The
   message names `#[private]`. We chose an error, not a silent skip: the
   author sees the decision in the source.
3. `New*` and `Update*` skip these fields when they serialize.
4. A `#[private]` column is redacted in the model `Debug` and is not a list
   filter or sort key.
5. `hash_password` returns `PasswordDigest`. `verify_password` takes
   `&PasswordDigest`.

## Consequences

- A leak through `Serialize` is a build error. A type alias passes the
  name check, but the serde derive then fails, because the type still has no
  `Serialize`.
- Breaking change for callers of `hash_password` and `verify_password`. The
  migration guide gives the fix.
- The commit-hook journal and the ledger keep the digest text, as the table
  does. They rebuild the row, so they cannot drop it. The guide tells apps
  not to show ledger history of such a table to a client.
- The types keep `Deserialize`, so `#[model]` can read them and a write
  struct can carry them. A client can send a digest to a handler that takes
  `Json<NewUser>`. The guide tells apps to set digests on the server only.
- Rejected: a generic `Secret<T>`. It needs generic Diesel impls and gives a
  weaker name in the error message.
