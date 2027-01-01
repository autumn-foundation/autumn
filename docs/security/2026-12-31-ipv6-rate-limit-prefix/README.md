# 2026-12-31: an IPv6 client got a new rate limit bucket for each address

## Surface

The bucket key of `crates/autumn-web/src/security/rate_limit.rs`. The global
limiter (`[security.rate_limit]`), the `#[throttle]` guard, the MCP envelope and
the media plugin's room limit all use it. The sweep found the same mistake in
the per-client quota of MCP background tasks
(`crates/autumn-web/src/mcp.rs`, `reserve_task`).

Released versions 0.3.0 to 0.12.0 have the flaw in the global limiter, and every
release with `#[throttle]` has it there. The MCP quota has it from 0.9.0.

## Threat model

Against an app that limits a public route per client IP, as the rate limiting
guide shows for `POST /login`, a script with no account passes the limit from
one ordinary IPv6 connection. A provider gives such a connection at least a /64
network, which is 2^64 addresses. The script sends each request from another of
them, and each address had its own full bucket.

The app author did what the guide says: "At most 5 login attempts per minute
per client IP". The routes that `autumn generate auth --magic-link` writes carry
the same guard.

The app must be reachable over IPv6: on its own listener, or through a trusted
proxy that forwards an IPv6 client address. Account lockout counts per account
and still applied. So did the magic link's cooldown per email address.

## Reproduction

`crates/autumn-web/tests/integration/security/rate_limit_ipv6_prefix.rs`:

```
cargo test -p autumn-web --test integration_tests rate_limit_ipv6_prefix
```

20 requests to a route with `#[throttle(limit = 5, per = "1h", key = "ip")]`:

| Client | Handler ran, before | After |
| --- | --- | --- |
| one IPv4 address | 5 | 5 |
| 20 addresses of one IPv6 /64 | 20 | 5 |

The global limiter gives the same result, on a direct listener and behind a
trusted proxy. Output: [trunk-failure.txt](trunk-failure.txt), then
[after.txt](after.txt).

## Root cause

The key was the whole address as text. For IPv4 that is one client or more. For
IPv6 it is a small part of one client. The login lockout log that
`autumn generate auth` writes already treats an IPv6 /64 as one client.

## Fix

`group_ipv6_network` replaces a public IPv6 address (`2000::/3`) in the bucket
key with its /64 network. Both callers, the global layer and `#[throttle]`,
apply it just before the tenant is added, so the memory and Redis stores get
the same key. A tier hook still sees the whole address. The MCP task quota uses
the same function.

Addresses outside `2000::/3` stay whole, because one /64 there holds many
clients: IPv4-mapped (every IPv4 client of a dual-stack listener), NAT64, unique
local and link-local. The `fd00::/8` address that stands for an iroh peer is in
this group. A test covers each range.

## What is left

Some providers give a client a /56 or a /48. Such a client still has 256 or
65,536 buckets. A larger group would put unrelated clients in one bucket, so
the fix stops at the /64. The guide says this and points to account lockout.

## Variant sweep

| Place | Result |
| --- | --- |
| `#[throttle]`, inline and named | same key, fixed |
| Fallback to the IP for `key = "token"` and `key = "principal"` | same key, fixed |
| Path overrides and the Redis store | same key, fixed |
| MCP envelope, media plugin rooms, CMS starter | use the same limiter, fixed |
| MCP background tasks, `max_tasks_per_caller` | same mistake: one client could fill the task store, so other clients' task calls ran as blocking calls. Fixed, with its own test |
| Cluster frame budget per iroh peer | keyed by endpoint id, not by address |
| Maintenance `allow_ips`, trusted proxies | match a range, keep no count |
| Session list, capsule, access log | record the address, keep no count |

## Compatibility

No signature or configuration key changes. Hosts that share one public IPv6 /64
now share a bucket, as IPv4 hosts behind one NAT address do. An app with many
such hosts can raise its limit or use `key = "principal"`. On a deploy with the
Redis store, public IPv6 clients start one new bucket.
