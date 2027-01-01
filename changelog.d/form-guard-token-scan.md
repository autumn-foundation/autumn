### Performance

- A file upload through a `multipart/form-data` form that has no submit token
  costs less CPU. The submit-token and CSRF guards read up to the first 2 MB of
  the form to find their field. They now skip ahead instead of testing each
  byte, and the submit-token guard no longer makes its own copy of what the
  CSRF guard read. The Mailgun inbound mail parser uses the same search.
