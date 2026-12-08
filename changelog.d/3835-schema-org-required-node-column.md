### Fixed

- **cli:** `autumn generate scaffold --schema-org <Type>` with no fields now
  makes the first column of a required node `NOT NULL` (#3835). Before, each
  column of the node was `Option<…>`, so a saved row could fail
  `autumn schema-org audit` with `missing-required`. The new `NOT NULL`
  columns are `location_address` on `Event`, `job_location_address` on
  `JobPosting`, and `address_street_address` on `LocalBusiness`,
  `FoodEstablishment`, `Restaurant` and `Store`. The generated form requires
  them. `scaffold_fields` in `autumn schema-org show --format json` changes to
  match. A `Place` now seeds `address` before `name`. Existing apps do not
  change: add a migration to make the column `NOT NULL`.
