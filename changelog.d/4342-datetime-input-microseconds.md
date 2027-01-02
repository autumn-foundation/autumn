### Fixed

- **forms:** saving an edit form no longer erases a stored date and time that
  has microseconds, such as one Postgres wrote with `now()` (issue #4342).
  `datetime_input`, `form_for` and scaffold edit pages sent up to 6 digits of a
  second, HTML allows 3, and the browser showed an empty field. The form now
  cuts the value to the millisecond, so a save drops the microseconds
  [no-plugin].
