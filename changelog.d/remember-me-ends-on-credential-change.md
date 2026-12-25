### Security

- `autumn generate auth`: turning two-factor on or off, adding or removing a
  passkey, and a password reset by an account with two-factor on now delete the
  account's remember-me chains. Before, a remember-me cookie from another
  device still signed in after these changes, with no password and no second
  factor. An app that is already generated must add the deletes by hand and end
  the old chains: see "Remember me" in `docs/guide/authentication.md`.
