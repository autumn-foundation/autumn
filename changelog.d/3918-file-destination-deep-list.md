### Fixed

- **replication:** a `path = …` replica destination now lists keys at any
  depth (#3918). Before, a directory more than 16 levels deep made each list
  fail. So a deep tree anywhere in the destination, or a deep `replica_key`,
  stopped replication, restore, the restore check, generation pruning,
  `autumn fleet restore`, `fleet lake` and `fleet delete`. The list now reads
  only the directories that can hold a key with the prefix, as on S3. It
  still skips symlinks.
