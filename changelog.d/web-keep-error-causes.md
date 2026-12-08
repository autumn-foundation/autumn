### Fixed

- The idempotency middleware and the outbox inbox answered `413` for any body
  read failure. They now answer `413` only when the body passed its cap, and
  `400` when the body stream failed, such as a client that closed the
  connection.
- The fleet's exclusive SQLite guard reported every failure as
  `FleetError::InUseElsewhere`. Only a busy or locked database is that now. A
  disk error or a file that is not a database is `FleetError::Unavailable`
  with the SQLite message.
- `[aeo.web_bot_auth] private_key_env` set to a value that is not Unicode gave
  "is not set". It is now `WebBotAuthError::KeyNotUnicode`. The value stays
  out of the error.
- SES inbound mail logs why the SNS certificate fetch failed when the egress
  guard refuses it or its body cannot be read.
- `autumn-storage-s3`: a credential variable set to a value that is not
  Unicode gave "is not set". It is now
  `S3BlobStoreError::CredentialEnvVarNotUnicode`. The value stays out of the
  error.
- Admin token forms: a `scopes` value that is not a JSON array of strings now
  says where the parser stopped.
