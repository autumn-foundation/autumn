### Security

- **aeo:** an x402-priced `#[ws]` route settles the payment before the socket
  opens. The handshake answers `101`, and Autumn settled only a `2xx`, so the
  payment was verified but never charged, and the same `PAYMENT-SIGNATURE`
  opened any number of sockets. A payment whose settlement fails now gets
  `402` and no socket.
