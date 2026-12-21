### Breaking Changes

- **Breaking:** outbox message ids and outbound webhook subscription and
  delivery ids are typed (ADR 0061, stage 5b). `OutboxMessage::id`,
  `current_message_id()`, `Inbox::seen` and the id the `Outbox` writers and
  `dispatch_in_tx` return use `outbox::OutboxMessageId`;
  `WebhookSubscription`, `WebhookDeliveryLog` and the `OutboundWebhookHandler`
  lookups use `webhook_outbound::{WebhookSubscriptionId, WebhookDeliveryId}`.
  The JSON shape and the columns are unchanged
  ([migration guide](docs/migrations/next.md#outbox-and-outbound-webhooks-message-subscription-and-delivery-ids-are-typed)).

### Added

- **outbox, webhooks:** `OutboxMessageId`, `WebhookSubscriptionId` and
  `WebhookDeliveryId`, with the `UserId` shape.
