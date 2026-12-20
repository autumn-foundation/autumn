# 2026-12-18: A tab in the step-up `return_to` sent `/reauth` to another host

## Surface

`autumn_web::step_up::validate_return_to`, which the generated
`POST /reauth` (`autumn generate auth`) calls on the posted `return_to`
before it redirects, and which `step_up::referer_path` (used by the admin
plugin's step-up gate) calls on a `Referer` path.

## Threat model

Against an app with the generated auth scaffold and a `#[step_up]` route, as
`docs/guide/step-up-authentication.md` shows, an attacker with no account
sends a signed-in user the link
`https://app.example/reauth?return_to=/%09/evil.example/login`. The real app
shows its real password prompt. After the user types the correct password,
the app answers `303 Location: /<TAB>/evil.example/login`, and the browser
goes to `evil.example`: a page the attacker controls, opened by the app right
after a password prompt, where "Incorrect password, try again" collects the
password. The guide says this redirect is "validated to be same-origin — no
open redirect", and the app author did nothing the guide told them not to do.

## Problem

`validate_return_to` refused a value that did not start with `/`, or that
started with `//` or `/\`. It passed `/<TAB>/evil.example`. The WHATWG URL
parser removes every ASCII tab and newline from the input before it parses,
so a browser reads that `Location` as `//evil.example`, a scheme-relative URL.
Chromium follows it (Playwright, see `trunk-failure.txt`). The form decoder
turns `%09` into a tab, and `HeaderValue` allows a tab, so the value reaches
the `Location` header unchanged.

A `\n` or `\r` in the value did not redirect off-site: `HeaderValue` refuses
it, so axum's `Redirect` answered 500 instead. A backslash past
the second byte (`/\t\evil`, `/a\..\..`) was also passed.

The other same-origin checks in the framework already refuse every ASCII
control byte and every backslash: `consent::safe_redirect_target` (also used
by the theme toggle and the admin impersonation banner),
`commentable::is_safe_return_path`, and the plugin sandbox's `check_href`.
`validate_return_to` was the one that did not.

## Reproduction

`crates/autumn-web/tests/integration/security/step_up_return_to_redirect.rs`:

```
cargo test -p autumn-web --features test-support --test integration_tests \
  security::step_up_return_to_redirect
```

The test mounts a `POST /reauth` with the generated handler's redirect step
(the same `validate_return_to` call and `/account` fallback), posts each
hostile `return_to`, and reads the `Location` the way a browser does. Red on
trunk-dev 18c21e0: `trunk-failure.txt`. Green after the fix: `after.txt`.

## Fix

`validate_return_to` refuses a backslash anywhere and any ASCII control byte,
the same set as its siblings. The signature and the accepted same-origin
paths are unchanged. `referer_path` and the generated `/reauth` get the fix
with no change of their own.

## Variant sweep

- `consent::safe_redirect_target`, `commentable::is_safe_return_path`,
  admin impersonation (`safe_redirect_target`), theme toggle
  (`safe_redirect_target`): already refuse control bytes and backslashes.
- Plugin sandbox `check_href`: refuses backslashes and control characters.
- `autumn-edge` node `is_safe_path`: a request path from the edge to the
  origin, not a browser redirect.
- Generated wizard, scaffold, CMS starter redirects: built from constants and
  ids, not from request text.

## Affected versions

Every released version with the generated reauth flow (at least 0.6.0
through 0.12.0).
