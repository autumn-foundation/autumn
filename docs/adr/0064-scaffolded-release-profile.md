# ADR 0064: A Scaffolded App Builds Its Release with Thin LTO

- Status: Accepted
- Date: 2026-12-31
- Deciders: Autumn maintainers
- Tags: performance, scaffold

## Context

A request in an Autumn app goes through Hyper, Axum, Tower, the framework, Diesel
and the app. Each is a crate of its own. Cargo's release profile does not
optimize across crates and splits each crate into 16 parts, so many small
functions on that path are calls that could be inlined.

The benchmark app with each profile, the same source. The app has one core, `wrk`
has 64 connections, and each number is the median of the paired ratios of six
rounds against Cargo's default:

| Scenario | thin LTO | thin LTO, one codegen unit |
|----------|----------|----------------------------|
| `/health` | +9% | +15% |
| JSON read | +8% | +12% |
| HTML page | +14% | +20% |
| JSON list | +9% | +13% |
| JSON create | +8% | +14% |

Fat LTO with one codegen unit served 1% to 5% more than the last column, in a
separate comparison of five rounds.

Build times of that app on four cores:

| Build | Cargo's default | thin LTO, one codegen unit |
|-------|-----------------|----------------------------|
| From nothing | 258 s | 430 s |
| After a change in the app | 14 s | 113 s |
| Peak memory of the largest process | 4.2 GiB | 4.5 GiB |

With line tables in the binary, a rebuild after a change in the app took 17 s with
Cargo's default, 81 s with thin LTO and 127 s with thin LTO and one codegen unit.

Cargo reads profiles only from the workspace root. A library cannot set one for
the app that depends on it.

## Decision

`autumn new` writes `lto = "thin"` and `codegen-units = 1` into the
`[profile.release]` table of the app's `Cargo.toml`. The `saas` and `cms` starters
and the benchmark app do the same.

## Consequences

- A new app serves more requests per second with no configuration.
- A release build is slower, most of all a rebuild after a small change. A Docker
  build or a deploy pays this. The development loop does not: `autumn dev` and
  `cargo test` do not use this profile.
- An existing app does not change. Its owner adds two lines to get the same.
- The profile is in the app, so the app can delete it.

## Alternatives

- **Thin LTO with Cargo's 16 codegen units.** It gives about two thirds of the
  gain, and a rebuild takes about a third less time. A release build is rare and
  a request is not, so the default is the faster app.
- **Fat LTO.** The last build step is not parallel and took more than 5 minutes
  for the benchmark app, for 1% to 5% more.
- **Document it only.** Most apps would run without it.
- **`panic = "abort"`.** The framework catches a panic in a handler and answers
  500. With `abort` one panic would stop the server.
