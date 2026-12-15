### Changed

- **perf:** [no-plugin] The SQL outbound webhook store
  (`SqlOutboundWebhookStore`, `OutboundWebhookPlugin::sql()`) keeps the
  statements every delivery runs (subscription reads, delivery-log read and
  upserts, failure count, reset and reactivation) prepared on each
  connection instead of preparing and closing them on every call. On
  Postgres, dispatching and delivering one webhook costs 45 syscalls instead
  of 76, 27% fewer instructions and 34% fewer allocations
  (`webhook_pg_deliver` bench). SQL text and results are unchanged.
