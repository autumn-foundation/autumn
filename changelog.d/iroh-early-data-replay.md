### Documentation

- **iroh:** the 0.12.0 note on 0-RTT covered only the client side. The
  endpoint still accepts 0-RTT data from other iroh clients, because iroh has
  no switch to refuse it. A replayed early request does not run: a handler
  gets a connection only after the handshake ends, and a replay cannot end it.
  The docs said that such a request could run once more in a race. They are
  corrected, and a test covers the wait (issue #4074).
