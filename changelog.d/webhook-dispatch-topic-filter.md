### Performance

- **webhook_outbound:** on Postgres, `SqlOutboundWebhookStore` matches the
  dispatched topic in SQL, so a dispatch reads only that topic's
  subscriptions instead of sending every active subscription (secrets
  included) to the app. At 50,000 subscriptions the read no longer walks the
  primary key row by row: buffers per dispatch 50,513 → 1,747 (−96.5%).
