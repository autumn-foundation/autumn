### Performance

- **mail:** the `smtp` transport keeps its connection to the mail server open
  for the next message. Before, each message opened a new connection, with a
  new TLS handshake and a new login. Up to 4 unused connections stay open, for
  30 seconds each. A refusal that only concerns the kept connection (such as
  `421 too many messages in this session`) sends the message again over a new
  one.
