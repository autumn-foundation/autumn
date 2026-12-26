### Added

- **deploy:** `autumn deploy check` and `autumn deploy up` load the config as
  the host gets it: the uploaded manifests and the three variables that the
  deploy sends. The new `host_config` row warns when the app would stop at boot
  there, and names the `.env` and shell settings and the encrypted credentials
  file that stay on your machine. It never prints a value and never stops a
  deploy.
