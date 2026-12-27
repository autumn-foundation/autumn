### Security

- `autumn generate auth --totp`: each check of a two-factor code now counts
  toward `[auth.lockout]`, at sign-in, on `/reauth`, and when two-factor is
  turned on or off. Before, nothing limited the guesses, so someone who had the
  password could find the six-digit code by trial. A correct password or magic
  link no longer resets the count of an account with two-factor on. An app that
  is already generated must copy the change by hand: see "Account lockout" in
  `docs/guide/authentication.md`.
