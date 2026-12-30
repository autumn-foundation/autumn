### Fixed

- **errors:** an error becomes a `503` `autumn.query_timeout` only when it is
  a real cancelled statement. A database error now decides by its SQLSTATE
  (`57014`), so a server with a non-English `lc_messages` gets the `503` too.
  An error that is only text needs the full Postgres message,
  `canceling statement due to statement timeout`. Before, any error whose
  message held `57014`, `statement timeout`, `query canceled` or
  `query_canceled` rendered as a `503`. A `400` that named a random id with
  those digits came back as a `503`.
