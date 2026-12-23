### Fixed

- **iroh:** a call to a peer that stopped without a QUIC close and started
  again now recovers in about 5 seconds, not 30 (issue #4068). The client
  closes a kept connection when the peer acknowledges nothing for 5 seconds
  after a request, and dials again.
