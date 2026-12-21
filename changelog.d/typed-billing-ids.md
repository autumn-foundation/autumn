### Breaking Changes

- **Breaking:** billing's local ids are typed (ADR 0061, stage 5).
  `Customer`, `Subscription`, `Invoice`, `DunningAttempt`, the store upserts
  and the provider requests hold `autumn_billing::{CustomerId,
  SubscriptionId, InvoiceId}`, and `BillingStore` lookups take them by
  reference. `CustomerRequest::user_id` is an `autumn_web::auth::UserId`.
  The JSON shape and the columns are unchanged
  ([migration guide](docs/migrations/next.md#billing-local-customer-subscription-and-invoice-ids-are-typed)).

### Added

- **billing:** `CustomerId`, `SubscriptionId` and `InvoiceId`, with the
  `UserId` shape: no `Deref`, `serde(transparent)`, a `Text` column, and a
  string OpenAPI schema.
