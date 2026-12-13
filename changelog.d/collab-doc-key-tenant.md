### Security

- **collab:** `doc_key` puts the tenant in the key inside a tenant scope
  (`tenant:{tenant}:{table}:{pk}:{column}`). Before, an app with `[tenancy]`
  and shard-local or per-tenant-database ids opened one live document for
  tenant A's note 1 and tenant B's note 1, so each tenant read and edited
  the other's text. Build the key in the handler and move it into the socket
  closure for `hub.close`; the socket task runs outside the tenant scope.
