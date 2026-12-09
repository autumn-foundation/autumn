### Fixed

- **runtime:** a panic while a framework lock is held no longer makes every
  later call on that lock panic too. The probe state behind `/health` and
  `/ready`, the in-memory flag, config and experiment stores, the policy
  registry, collab documents, presence, tenant cells, the shared cache and
  the inspector now recover the poisoned lock and go on with its data. Their
  `# Panics` doc sections for a poisoned lock are gone.
