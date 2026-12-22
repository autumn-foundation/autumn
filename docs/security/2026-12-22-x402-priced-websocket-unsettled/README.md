# 2026-12-22: An x402-priced WebSocket opened without charging the client

## Surface

The x402 layer (`crates/autumn-web/src/aeo/commerce.rs`, `X402Service::call`)
in front of a `#[ws]` route that `[[aeo.paid_routes]]` prices.

## Threat model

Against an app that prices its `#[ws]` feed with `[[aeo.paid_routes]]`, as
`docs/guide/aeo.md` shows for a `GET` route, an anonymous payment client that
signs one valid payment opens any number of sockets and is never charged. The
guide says "a priced route never runs free" and "one payment works once per
process", and names no exception for WebSockets, so the app author did nothing
the guide told them not to do.

The attacker needs a payment the facilitator verifies: a funded wallet and one
signature. Nothing leaves the wallet.

## Problem

For `GET` and `HEAD`, x402 runs the handler first and settles only a
`status.is_success()` answer, so that a failed or redirected page is not
charged. A WebSocket handshake answers `101 Switching Protocols`, which is not
a `2xx`. The layer treated it as "never settled": it returned the `101`
unsettled and dropped the payment claim, which freed the payment. The socket
opened, and the same `PAYMENT-SIGNATURE` was good for the next one, until the
signature expired.

The unpaid handshake was refused with `402`, so the route looked priced.

## Reproduction

`crates/autumn-web/tests/integration/security/priced_websocket.rs`:

```
cargo test -p autumn-web --features test-support,ws,http-client \
  --test integration_tests security::priced_websocket
```

The tests run the app on a TCP port, mock the facilitator, and open the socket
with `tokio-tungstenite`. On trunk-dev 991c0ec one payment opens two sockets,
and a payment whose settlement the facilitator would refuse opens one too:
`trunk-failure.txt`. After the fix: `after.txt`.

## Fix

A `101` counts as a paid answer, so it is settled as a `2xx` is. The
connection switches protocols only after the `101` is written, so nothing goes
over the socket before the facilitator settles. If settlement fails, the client
gets `402`, and the upgrade never happens.

## Variant sweep

- Every other `is_success()` in the framework that decides a side effect
  (outbound webhooks, alerts, sync, static build, MCP disposition) reads a
  response that cannot be a `101`.
- Server-sent events and other streamed answers are `200`: settled before the
  first byte.
- `3xx`, `4xx` and `5xx` answers of a priced `GET` stay unpaid, as documented
  and tested (`a_failed_or_redirected_handler_is_never_settled`).
- `POST`, `PUT`, `PATCH`, `DELETE`: settled before the handler runs, whatever
  it answers.
- MCP tools: `#[ws]` routes are not tools.
- Builds without `http-client`: a priced route answers `503` before any
  handshake.
- Replay key, amount and route matching, static pages, locale prefixes,
  `HEAD`, the CSRF exemption: read, no way past the charge found.

## Affected versions

0.9.0 (first release with x402) through 0.12.0, for apps with the `ws` and
`http-client` features that price a WebSocket route.
