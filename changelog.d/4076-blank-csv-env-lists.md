### Fixed

- **config:** an empty comma-separated `AUTUMN_*` value now gives an empty list,
  not a list with one blank entry (issue #4076). `AUTUMN_CLUSTER__SEED_PEERS=`
  no longer stops boot on the iroh transport. Stray commas are ignored for
  every list key. Four keys still allow nothing when blank, because their empty
  list allows everything: `AUTUMN_SECURITY__TRUSTED_PROXIES__RANGES`,
  `AUTUMN_SECURITY__RATE_LIMIT__TRUSTED_PROXIES`,
  `AUTUMN_SECURITY__UPLOAD__ALLOWED_MIME_TYPES` and
  `AUTUMN_DEV__DEVTOOLS_EXTENSION_IDS`. They now print a warning.
