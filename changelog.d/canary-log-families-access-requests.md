### Fixed

- **cli:** `autumn canary verdict --log-families` tests only the requests the
  access log recorded (#4056). A warning from a request the access log skips
  (an `/actuator` scrape) or with no request id (a background job) was counted
  against the access-log request count, so the same background warning on both
  replicas failed a canary that took a small share of the traffic. Those events
  are now reported as outside access-logged requests and not tested, and a log
  whose access-log records carry no `request_id` exits 1 with a message saying
  so.
