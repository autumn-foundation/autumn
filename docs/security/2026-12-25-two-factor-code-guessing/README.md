# 2026-12-25: Two-factor codes could be found by trial

## Surface

The handlers that `autumn generate auth --totp` writes and that check a code:
`login_verify`, `two_factor_confirm`, `two_factor_disable`
(`crates/autumn-cli/src/generate/auth/totp.rs`) and `reauth`
(`crates/autumn-cli/src/generate/auth/routes.rs`).

Apps generated with `--totp` are affected. The framework crate is not. Checked
on trunk-dev d722e88. The flaw is item M3 of the public
[authentication audit of 2026-08](../../reports/auth-pipeline-security-audit-2026-08.md).

## Threat model

The attacker has the victim's password, from a leak or a phishing page. The
victim has two-factor on, which exists for this case.

The attacker signs in with the password and gets the code page. Nothing counted
the wrong codes there, and the pending sign-in stayed valid. A code has six
digits and three codes are valid at a time, so a script finds one. The attacker
is then signed in to the account, with step-up already satisfied.

An attacker with only a signed-in session could guess in the same way on
`/account/2fa/disable`, which turns two-factor off with a code alone.

The generated notes for the app said that this limit was not included and to add
it before use on the open internet. The guide in this repository did not say
so. It describes the account lockout as a default of the generated app.

## Reproduction

`generated_two_factor_codes_cannot_be_guessed`
(`crates/autumn-cli/tests/generate.rs`) generates an app, migrates a Postgres
testcontainer, boots the app and drives it over HTTP. All accounts and keys are
made by the test. It sends 12 wrong codes to each page, with the correct
password again after the first six on the sign-in page and with each guess on
`/reauth`. Then it sends the correct code. The default threshold is 10.

```
cargo test -p autumn-cli --test generate generated_two_factor_codes_cannot_be_guessed -- --ignored --exact
```

| Page | Correct code after 12 wrong ones, before | After the fix |
| --- | --- | --- |
| `/login/verify` | accepted | refused |
| `/reauth` | accepted | refused |
| `/account/2fa/disable` | accepted | refused |
| `/account/2fa/confirm` | accepted | refused |

The test also sends 40 wrong codes in parallel: 10 are checked. After the
cool-off the owner signs in, and the count is 0 again.

Two unit tests in `crates/autumn-cli/src/generate/auth/tests.rs` read the
generated handlers. They also cover the magic-link reset, which the live test
does not drive.

Full output: [trunk-failure.txt](trunk-failure.txt), [after.txt](after.txt).

## Root cause

Only the password counted toward `[auth.lockout]`. A correct password also set
the count to 0. So counting wrong codes alone is not enough: the attacker has
the password, and signs in again to get new attempts.

## Fix

- `take_second_factor_attempt` counts an attempt on the account row before the
  code is checked. It refuses when the account is locked or at the threshold.
  Because it counts first, parallel requests get no extra guesses.
- `clear_second_factor_attempts` resets the count after a correct code.
- `login`, `reauth` and `magic_link_verify` keep the count of an account with
  two-factor on. An expired lock still starts a new count.

With the defaults (10 attempts, then 15 minutes), an attacker gets 960 guesses
a day, a chance of about 0.3% per day. `enabled = false` or `threshold = 0`
removes the limit, as it does for passwords.

## Variants

- Password reset and email confirmation do not write the count, and send an
  account with two-factor on to `/login/verify`.
- The OAuth callback parks the sign-in at `/login/verify` too.
- A passkey sign-in checks no code. It still ignores the lock (audit item
  L13c).
- `autumn generate auth` without `--totp` writes the same handlers as before.

## Compatibility

No migration: the `failed_attempts` and `locked_at` columns exist already. An
account with two-factor on now locks after wrong codes, for the same time as
after wrong passwords. Someone who knows only the email address could lock an
account before this change too. While locked, the account also cannot turn
two-factor on or off. An app that is already generated does not get the fix. The
guide lists the parts to copy.
