### Performance

- **auth:** `autumn generate auth` indexes the token digests that the emailed
  links use: email confirmation, email change and password reset. Before, each
  click read the whole users table. An app with an older generated migration
  needs [two new indexes](docs/guide/authentication.md#indexes-for-the-emailed-links).
