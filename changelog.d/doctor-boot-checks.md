### Added

- `autumn doctor`'s `config_values` check runs the checks that the app makes
  after the config loads, not only the loader. It fails on a header tenancy
  source with no `tenancy.header_trust`, an unusable `[push]` key, a probe path
  or actuator prefix that cannot mount, a weak previous signing secret, and an
  idempotency or submit-token store that boot refuses. It warns on a session,
  storage or idempotency backend that stops the boot unless the app's code
  replaces it. Until now it said "boot accepts the values" for all of these.
  (#4198)
