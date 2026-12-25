# 2026-12-23: A request in flight during logout made the old session cookie work again

## Surface

`autumn_web::session::SessionLayer`, which every app with cookie sessions has,
and the `SessionStore` write behind it (`MemoryStore`, `RedisStore`, custom
stores).

## Threat model

Against an app that logs users out as `docs/guide/authentication.md` shows
(`session.destroy()`, or `session.clear()` and `session.rotate_id()`), an
attacker who holds a captured session cookie can keep the victim's
authenticated session after the victim logs out or changes the password. The
guide says that both calls "invalidate the old server-side record", so that "a
captured cookie cannot be replayed afterwards". The app author did nothing the
guide told them not to do.

The attacker needs one route that writes the session after it reads the request
body, such as a form that sets a flash message. It does not have to be a
sensitive route.

The same race needs no attacker to do harm: a second tab with a request in
flight could undo the user's own logout, because its response also set the old
cookie again.

## Problem

The layer loads the session when the request headers arrive, before the body is
read. After the handler it called `store.save(id, data)`, which writes without a
condition (`HashMap::insert`, `SETEX`). Nothing compared the store's state with
what the request had loaded:

1. The attacker sends the headers of `POST /comment` with the captured cookie
   and holds back the last bytes of the body. The layer loads the session.
2. The victim logs out. The layer deletes the record. The cookie gets 401.
3. The attacker sends the last bytes. The handler pushes a flash message, and
   the layer saves the whole session, `user_id` included, under the old id.
4. The cookie works again. On Redis it lasts until the TTL ends, and each write
   renews the TTL. In memory it lasts until the process restarts.

`server.timeouts.request_timeout_ms` (30 s in `prod`) limits one held request.
It does not limit an attacker who overlaps several.

## Reproduction

`crates/autumn-web/tests/integration/security/session_logout_race.rs`:

```
cargo test -p autumn-web --features test-support,redis --test integration_tests \
  security::session_logout_race -- --include-ignored
```

The tests drive the full router: sign in, hold `POST /comment` open with a
streamed body, log out, check that the cookie gets 401, finish the body, and
read a `#[secured]` page with the old cookie. Red on trunk-dev 95e5804:
`trunk-failure.txt`. Green after the fix, also on real Redis: `after.txt`.
With only the new check in `save_session` switched off, five of the six tests
fail again. The sixth is the control for a live session.

## Fix

`SessionStore` has a new provided method, `update`: write only if the session is
still in the store, and return whether it wrote. `save_session` uses it for a
session that was loaded from a cookie and keeps its id. When `update` returns
`false`, the changes are dropped and the response has no session cookie. It does
not expire the cookie either, because the browser can already hold the cookie of
a newer session under the same name.

- `MemoryStore`: check and write under one write lock.
- `RedisStore`: `SET key value XX EX ttl`.
- Custom stores: the default loads and then saves. It is not atomic, so it
  closes the held-request attack and leaves a window of one store round trip.

A new session and a rotated session still use `save`: their id is new.

## Variant sweep

- `destroy()`, `clear()` + `rotate_id()`, and a rotation that keeps the user
  signed in (password change): all three were open, all three are tested.
- Memory, Redis, and a store with only the three old methods: tested.
- `ArcSessionStore`, the erased store every `AppBuilder` app uses: forwards
  `update` to the store's own override. A unit test fails if it falls back to
  the default.
- Idempotency: the deferred commit and its alias keys still finalize when the
  session is gone. Existing suites pass unchanged.
- `autumn generate auth`: `require_tracked_session` checks a database row, so
  handlers that call it already refused the revived session. Routes with only
  `#[secured]` did not.

## Not covered

A request that itself calls `rotate_id()` and finishes after the logout still
creates its new session with the data it loaded. Refusing it would break a login
form that is submitted twice, where the second request finds the first one's old
id gone. The guide now says so. An attacker needs a route that rotates a
signed-in session without asking for a credential.

## Compatibility

Additive: a provided trait method. No status code, config key, cookie attribute
or stored format changes. A custom store does one extra `load` per changed
session until it overrides `update`. A session that expires in the store while a
request runs is no longer re-created by that request.

## Affected versions

The same load and unconditional save are in the v0.5.0, v0.8.0 and v0.12.0
sources, so every release from at least 0.5.0 through 0.12.0.
