# 2026-12-21: The generated account forms wrote plaintext passwords into failure capsules

## Surface

The request body that a failure capsule records, and the built-in key list
that masks it:

- `log::filter::DEFAULT_FILTER_KEYS` (`crates/autumn-web/src/log/filter.rs`),
  the defaults of every `ParameterFilter`.
- `capsule::redact` (`crates/autumn-web/src/capsule/redact.rs`), which masks a
  urlencoded or JSON body field only when its name matches that list.
- The change-password (`POST /account/password`) and change-email
  (`POST /account/email`) routes that `autumn generate auth` writes
  (`crates/autumn-cli/src/generate/auth/routes.rs`).

Feature `reporting` (default) with `[failure_capture] enabled = true`.
Affects 0.7.0 to 0.12.0: the generated forms have these names since 0.6.0,
and capsules exist since 0.7.0. Checked on trunk-dev 97b9734.

## Threat model

Against an app that uses the account pages `autumn generate auth` writes and
turns on failure capture as `docs/guide/failure-capsules.md` describes,
anyone who can read a capsule (an operator, a contractor handed one to
replay, a backup of the capsule directory) gets a user's current and new
password in the clear. Any 5xx on those two routes is enough: a pool
timeout, a lost connection, a failed update.

The app author did nothing the guide told them not to do. The guide says
form fields that match `[log] filter_parameters` are masked, and that the
list covers `password` and `password_confirmation` out of the box. It also
says names are matched exactly, and that an app must add its own prefixed
names. But these names are not the app's: the framework's own generator
writes `current_password`, `new_password` and `new_password_confirmation`,
and the framework's own list does not cover them. The database holds only a
digest, so the capsule is the only place the plaintext lands. That makes the
capsule more sensitive than the database dump the guide compares it to.

## Reproduction

`crates/autumn-web/tests/integration/security/capsule_password_change_fields.rs`
posts the generated forms' fields to handlers that fail with a 500, as the
generated handlers do when the database is unreachable, and reads the
capsule file.

```
cargo test -p autumn-web --test integration_tests security::capsule_password_change_fields
```

On trunk-dev both tests fail. The capsule body is the form, verbatim:

```
"text": "current_password=current-password-sentinel-capsule&new_password=new-password-sentinel-capsule&new_password_confirmation=new-password-sentinel-capsule"
"text": "new_email=ada%40example.com&current_password=current-password-sentinel-capsule"
```

Full output: [trunk-failure.txt](trunk-failure.txt). After the fix:
[after.txt](after.txt).

(Run locally as a temporary `[[test]]` target that includes the module by
`#[path]`, because the consolidated binary does not link on a 15 GB box. The
module is declared in `security/mod.rs` behind `reporting`, so CI runs it in
`integration_tests`.)

## Root cause

`ParameterFilter::matches_key` compares the normalized name for equality
(`log/filter.rs`). That is the documented contract, and it is right: a
substring match would mask `passwordless` and `password_reset_sent_at`.
`DEFAULT_FILTER_KEYS` lists the password names of the generated sign-up and
reset forms, but not the three names of the account forms written next to
them.

## Fix

Add `current_password`, `new_password` and `new_password_confirmation` to
`DEFAULT_FILTER_KEYS`. Every surface that uses the filter masks them:
capsules, shadow samples, the dev error page and log scrubbing.
`[log] unfilter_parameters` still opts any of them back out. The capsule
module is not changed.

## Variant sweep

- Other framework-written form fields: sign-up, sign-in, reset and reauth
  post `password` / `password_confirmation` / `token` (all masked).
  `/login/verify` posts `code` and `/reauth` posts `totp_code`, which carry a
  TOTP code or a single-use recovery code. Left alone: using one also needs
  the password-verified pending session, and `code` is too generic a name to
  mask by default.
- OAuth2 token exchange (`client_secret`, `code`, `code_verifier` in the
  body): goes through `auth::HttpClient`, a plain reqwest wrapper that the
  capsule effect recorder does not see. Not recorded.
- OAuth2 callback `?code=&state=`: recorded on a 5xx, but the code is
  single-use and bound to the PKCE verifier in the session.
- The admin plugin writes no password fields.

## Compatibility

No signature changes. Three more keys are masked by default. Replaying a
capsule from those two routes now hands the handler `[FILTERED]` for the
passwords, as replaying one from the sign-in form already does. Fragment:
`changelog.d/filter-generated-account-passwords.md`.
