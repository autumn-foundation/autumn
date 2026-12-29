# 2026-12-29: one changed `Content-Type` byte skipped the CAPTCHA

## Surface

`BotProtectionLayer` (`crates/autumn-web/src/security/captcha.rs`), which
`[bot_protection] enabled = true` puts in front of every route, and the
`Form<T>` extractor behind it.

Released versions 0.9.0 to 0.12.0 have the flaw. 0.5.0 to 0.8.0 do not.

## Threat model

Against an app that turns on `[bot_protection]` and takes a public form with
`Form<T>`, as the bot protection guide shows, a script with no account can run
the handler with no CAPTCHA token. It sends the form with
`Content-Type: application/x-www-form-urlencoded-x`.

The app author did what the guide says. The guide promises that a form request
that fails the challenge never reaches a handler. The sign-in, sign-up and
password-reset forms of `autumn generate auth` take `Form<T>`, so on those the
CAPTCHA did not stop password spraying or mass sign-up. Account lockout, rate
limits and CSRF still applied: the script loads the page and sends the CSRF
token, as any client can.

## Reproduction

`crates/autumn-web/tests/integration/security/captcha_content_type_bypass.rs`,
through `TestApp` with bot protection and CSRF from the configuration:

```
cargo test -p autumn-web --test integration_tests captcha_content_type_bypass
```

| `Content-Type`, no CAPTCHA token | Before | After |
| --- | --- | --- |
| `application/x-www-form-urlencoded` | 400 | 400 |
| `application/x-www-form-urlencoded-x` | 200, handler ran | 400 |
| `application/x-www-form-urlencodedx; charset=UTF-8` | 200, handler ran | 400 |
| `application/x-www-form-urlencoded, text/plain` | 200, handler ran | 400 |
| `application/x-www-form-urlencoded/json` | 200, handler ran | 400 |

Output: [trunk-failure.txt](trunk-failure.txt), then [after.txt](after.txt).

## Root cause

The guard and the extractor decided "is this a form?" with two rules.

- axum's `Form` and `RawForm` accept a `Content-Type` that *starts with* the
  media type (`has_content_type` in axum 0.8).
- The guard matched the exact media type, through `media_type::is_media_type`.

The guard used a prefix match until PR #3268 (0.9.0), which moved every form
check to one exact, case-insensitive helper. That was right for the extractors
Autumn writes. For a guard it left every type between the two rules unchecked.

## Fix

`media_type::may_be_read_as_urlencoded` is a case-insensitive prefix match, so
it covers both axum's rule and Autumn's. The guard uses it to decide whether to
challenge and to read the token. A test runs axum's own `RawForm` on the same
types, so a type that axum accepts and the guard does not fails the build.

The other option was to make `Form<T>` refuse such a type. An app can also use
axum's `Form` directly, and the guide shows a hand-built router, so that would
leave the hole open there.

## Variant sweep

| Check | Behavior on a near-miss type | Result |
| --- | --- | --- |
| Submit-token guard | did not read the token, so a repeat was not caught | same fix |
| CSRF layer | does not read the body token, answers 403 | fails closed, unchanged |
| Method override | does not rewrite the method | fails closed, unchanged |
| `ChangesetForm`, `NestedChangesetForm` | 415 | exact match, unchanged |
| Failure capsule redaction | looks for the type anywhere in the header | already covers it |
| `multipart/form-data` and JSON | not challenged, as the guide says | unchanged, see below |

With the `multipart` feature on, `ChangesetForm` also reads
`multipart/form-data`, which the layer does not challenge by design. So a
client can send a `ChangesetForm` route its form as multipart and skip the
CAPTCHA. The guide said that multipart passes, but not that this covers a form
that has no file. It says so now. A change of that default would refuse
uploads that work today, so it is not part of this fix.

## Compatibility

Not breaking. No browser sends a changed form type. A client that sends one
with a good token still gets through, with its body whole.
