### Fixed

- **tenancy:** boot now refuses a `tenancy.source` it does not know, such as
  `source = "subdomian"`, when tenancy is enabled. The app started before, and
  answered `500` to every request except the probes.
