### Fixed

- `autumn generate admin` compiles for a model with a date or time column, and
  for the `User` that `autumn generate auth` writes. The adapter passed
  `&new_row` and `&diesel_changeset` to Diesel, which takes these models only
  by value since 0.11. An adapter that you generated before: change them to
  `.values(new_row)` and `.set(diesel_changeset)`.
