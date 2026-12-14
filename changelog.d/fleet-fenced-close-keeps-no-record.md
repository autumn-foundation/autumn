### Fixed

- **fleet:** a generation-mode fleet database closed after its host learned
  that a newer epoch owns the slot (from the epoch marker written at open, or
  from a replicator) no longer keeps its last generation as unshipped work.
  The close treated the stopped ship as a failed ship, so health listed an
  unshipped generation until a retry dropped it.
