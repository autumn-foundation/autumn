# 2026-12-28: `#[intercept(Layer::new(..))]` mounted no layer

## Surface

`#[intercept]` on a route macro (`#[get]`, `#[post]`, `#[put]`, `#[patch]`,
`#[delete]`, `#[oauth2_callback]`). The argument is read by
`extract_interceptors` in `crates/autumn-macros/src/parse.rs`.

The behavior is public in issue #4256 and in a warning in the middleware guide.
Released versions up to 0.12.0 have it.

## Threat model

Against an app that puts a layer that refuses requests on a route with
`#[intercept(ApiKeyLayer::new(KEY))]`, anyone without an account can call that
route, because the layer is not there.

The guide names a bearer-token layer on an API route as the second most common
use of the attribute. A layer that checks a key has an argument, and
`Layer::new(..)` is how an argument is given to every other layer API. The build
had no error and no warning. The guide did warn about it, on the same page.

## Reproduction

One guard layer, two routes, over HTTP through `TestApp`, without a key:

| Route | Answer on trunk-dev |
| --- | --- |
| `#[intercept(ApiKey::new("k"))]` | 200, the body |
| `#[intercept(PARTNER)]`, a `const` of the same layer | 401 |

The committed tests assert the compile error, because the attribute can no
longer be built into a route:

```
cargo test -p autumn-macros route_macro_re
cargo test -p autumn-web --test integration_tests compile_fail_tests
```

Output: [trunk-failure.txt](trunk-failure.txt), then [after.txt](after.txt).

## Root cause

`extract_interceptors` parsed the argument as a `syn::Path`, ignored a parse
error, and removed the attribute from the handler. So the compiler never saw
the argument.

## Fix

An argument that is not one path is an error at that argument. The macro
reports all of them in one build, and keeps the handler, so that no second
error hides the first.

The other option was to accept any expression. That would start to run layers
that have never run, with no notice to the author. It stays possible later: a
compile error can become valid code without a break.

## Variant sweep

| Shape | Before | Now |
| --- | --- | --- |
| `#[intercept(L::new(..))]`, `#[intercept(L { .. })]` | no layer | error |
| `#[intercept(A, B)]` | neither layer | error |
| `#[intercept]`, `#[intercept()]`, `#[intercept = ".."]` | no layer | error |
| `#[edge]` with `#[intercept(L::new(..))]` | passed the check that refuses `#[edge]` with a layer | error |
| `#[intercept]` on `#[static_get]` and `#[ws]` | unknown attribute, already an error | same |
| `#[secured]`, `#[authorize]`, `#[step_up]`, `#[throttle]`, `#[public]` arguments | read by their own macros, which return the parse error | same |

## Compatibility

Breaking: code that compiled does not. Migration note in
`docs/migrations/next.md`, fragment
`changelog.d/4256-intercept-argument-not-a-path.md`. No runtime change for a
route that compiles.
