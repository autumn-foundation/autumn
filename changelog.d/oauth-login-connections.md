### Performance

- **auth:** an `OAuth2`/OIDC login keeps its connections to the provider open
  for the next login. Before, each of its two provider requests opened a new
  connection, with a new TLS handshake.
