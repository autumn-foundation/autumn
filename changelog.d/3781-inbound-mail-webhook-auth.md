### Security

- **inbound-mail:** a Mailgun endpoint accepts each signed token once (#3781).
  Mailgun signs `timestamp || token` and not the message, so a captured
  signature could carry any number of new bodies inside the 5-minute window.
  A repeat of a dispatched token now gets `200` and dispatches nothing; a
  repeat while the first dispatch still runs gets `409`, which Mailgun retries. A dispatch that
  does not finish (an error, a panic, the request timeout) releases its token,
  so Mailgun's retry still goes through. The set is in
  memory, per endpoint and per process.
- **inbound-mail:** the SES route decodes the SNS body once and passes the same
  value to the signature check and the parser (#3781).
- **inbound-mail:** `AUTUMN_SES_SKIP_SNS_VERIFICATION=1` now logs once when it
  lets a notification through: an error in a `prod` profile, a warning in all
  others (#3781).

### Added

- **inbound-mail:** `InboundMailRouter::dangerously_skip_sns_verification()`
  turns off SNS verification on the SES endpoints of one router, for tests that
  post unsigned fixtures (#3781).

### Deprecated

- **inbound-mail:** `inbound_mail::SKIP_SNS_VERIFICATION`. It turns off SNS
  verification for the whole process. Use
  `InboundMailRouter::dangerously_skip_sns_verification()` (#3781).
