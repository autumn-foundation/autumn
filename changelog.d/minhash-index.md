### Added

- **minhash_index:** `MinHashIndex` finds the stored `MinHash` sketches
  similar to a new one without comparing against all of them
  (locality-sensitive hashing by banding). `MinHashIndex::for_threshold(128,
  0.5)` picks the bands for the similarity you care about; `similar(&sketch,
  0.8)` compares only the few entries that share a band and returns the
  matches, most similar first. `probability` reads the candidate curve at
  any similarity. No feature, no dependency.
