# 2026-12-24: Old remember-me logins survived two-factor and passkey changes

## Surface

The handlers that `autumn generate auth` writes, and the table of remember-me
chains (`user_remember_tokens`):

- `two_factor_confirm`, `two_factor_disable` and `login_verify`
  (`crates/autumn-cli/src/generate/auth/totp.rs`).
- `passkey_register_finish` and `passkey_revoke`
  (`crates/autumn-cli/src/generate/auth/passkey.rs`).

Apps generated with `--totp` or `--passkeys` are affected. The framework crate
is not. Checked on trunk-dev 7f3fc47. The flaw is item L13 of the public
[authentication audit of 2026-08](../../reports/auth-pipeline-security-audit-2026-08.md).

## Threat model

The attacker has a victim's remember-me cookie, copied from a shared or stolen
computer. The victim notices, and does what a careful user does: turns on
two-factor, or resets the password.

The generated middleware signs in a request with a valid remember-me cookie,
with no password and no second factor. The five handlers revoked the tracked
sessions but not the remember-me chains. So the attacker sent the old cookie
and got a new session on an account that two-factor protects. The chain
extends its expiry each time the cookie is used, so this has no end date.

An account with two-factor on cannot get a new chain. Only chains from before
the change matter, which is the case the victim wants to end.

The generated code already promised the opposite. `revoke_all_remember_tokens`
says it is "Used on … credential change", and `change_password` and
`reset_password` delete the chains.

## Reproduction

`generated_two_factor_changes_end_remembered_logins`
(`crates/autumn-cli/tests/generate.rs`) generates an app, migrates a Postgres
testcontainer, boots the app and drives it over HTTP. All accounts and keys are
made by the test. A second browser that has only an old remember-me cookie
asks for `/account` after each change.

```
cargo test -p autumn-cli --test generate generated_two_factor_changes_end_remembered_logins -- --ignored --exact
```

| After | Before the fix | After the fix |
| --- | --- | --- |
| two-factor on | 200 | 401 |
| password reset, two-factor on | 200 | 401 |
| two-factor off | 200 | 401 |

For the second and third rows the test puts the old chains back first. They
stand for an account that turned two-factor on before the fix.

`every_credential_change_revokes_remember_chains`
(`crates/autumn-cli/src/generate/auth/tests.rs`) reads the seven generated
credential-change handlers. It covers the two passkey handlers, which the live
test does not drive.

Full output: [trunk-failure.txt](trunk-failure.txt), [after.txt](after.txt).

## Root cause

The deletes were written inline in `change_password` and `reset_password`. The
TOTP and passkey handlers have their own templates, and each one only called
the session helper. No test compared the handlers.

## Fix

A generated function, `revoke_remember_rows(conn, user_id)`, deletes an
account's chains. The five handlers call it inside the transaction that makes
the change, so the change and the revocation commit together.
`login_verify` calls it only when it stored a new password.
`revoke_on_credential_change` does not control it, the same as for a password
change.

## Variants

- `change_password`, `reset_password` and `schedule_account_deletion` already
  delete the chains.
- `confirm_email_change` revokes nothing. The docs do not list it as a
  credential change, so it is not changed here.
- Magic-link sign-in changes no credential.
- `examples/saas` and the saas starter issue remember-me cookies, but have no
  password change, reset or second factor.

## Compatibility

The current device's remember-me login ends too, as on a password change. Its
session stays. An app that is already generated does not get the fix: the guide
gives the delete to add and the SQL to end old chains.
