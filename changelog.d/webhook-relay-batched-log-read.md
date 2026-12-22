### Performance

- **webhooks:** the outbox relay reads the delivery logs of a message's
  subscriptions with one call, not one per subscription. The new provided
  method `OutboundWebhookHandler::get_delivery_logs_by_id` defaults to one
  `get_delivery_log` per id, so a custom store keeps working;
  `SqlOutboundWebhookStore` answers it on Postgres with one `= ANY($1)`
  statement per 10,000 ids. A message to 12,000 subscriptions sends about 2
  log reads instead of 12,000 (workload statements −16.8%, buffers equal).
