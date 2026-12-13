# 2026-11-30 — A cross-site page could open a session-authenticated WebSocket

## Surface

`autumn_web::security::CsrfLayer`, for every `#[ws]` route (and any
`WebSocketUpgrade` handler) that authenticates the upgrade from the session
cookie.

## Problem

The CSRF layer passes a `WebSocket` handshake without a token: it is a `GET`
(HTTP/1.1) or an extended `CONNECT` (HTTP/2) that the layer treats as safe,
because a browser cannot add a header to it. Nothing checked the `Origin`
instead. The `#[ws]` guard error message and `websockets.md` tell apps to
authenticate the upgrade with a `Session` (or other) extractor.

Attack, against an app with CSRF on and `session.same_site = "None"` (the
thin-client guide's advice for a cross-context client):

1. A signed-in user visits `https://attacker.example`.
2. The page runs `new WebSocket("wss://app.example/account/feed")`. The
   browser attaches the `SameSite=None` session cookie and sends
   `Origin: https://attacker.example`.
3. The upgrade extractor sees the victim's session. The socket opens as the
   victim. The page reads and writes it.

With the default `SameSite=Lax` the browser withholds the cookie from a
cross-site handshake, so the attacker must be same-site (a sibling
subdomain).

## Fix

While CSRF is on, a `WebSocket` handshake with an `Origin` header must come
from this app (the same host and scheme check that `_method` overrides use,
through `ResolvedClientIdentity`) or from an `[cors] allowed_origins` entry
(`*` trusts nothing). Otherwise `403`. No `Origin` (a client that is not a
browser), an exempt path, and CSRF off are not checked.

## Tests

`crates/autumn-web/tests/integration/security/ws_cross_site_hijack.rs`, over a real TCP
socket with `tokio-tungstenite`.

## Files

- `trunk-failure.txt`: the red run before the fix.
- `after.txt`: the green run after it.
