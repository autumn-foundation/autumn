# Bounce-suppression check of a multi-recipient send

`Mailer::send` drops every recipient on the bounce/complaint suppression list
before it hands the message to the transport
(`crates/autumn-web/src/mail.rs`, `send_inner`). With `PgSuppressionStore`
that list is the `mail_suppressions` table.

Before, `send` asked the store about each recipient in turn, and the store
answered each with its own `SELECT COUNT(*)` and its own pool checkout: a
send to N recipients cost N statements. A list mail (`list_unsubscribe`)
pays this before its one batched unsubscribe lookup, so a newsletter to
20,000 readers issued 20,000 suppression statements.

Now `send` calls `SuppressionStore::is_suppressed_many` once, and
`PgSuppressionStore` answers it with one `address = ANY($1)` statement per
50,000 distinct addresses.

## Fixture

`fixture.sql`, seeded (`setseed(0.4127)`):

- `mail_suppressions`: 500,000 canonical addresses (109 MB with its primary
  key). Reasons: hard bounce 85%, complaint 12%, manual 3%. Webmail domains
  hold 58% of the addresses, 20,000 company domains the rest.
- `recipients`: the `to` list of one send, in order. 3% of the addresses are
  suppressed, 1% repeat an earlier recipient, 20% carry a display name and
  10% start with a capital letter. The store canonicalizes them before it
  queries, as `canonical_subscriber` does.

Three sends: 200, 2,000 and 20,000 recipients.

## Run

```text
createdb ledger_mail
PGDATABASE=ledger_mail docs/perf/mail-bounce-suppression/run.sh 500000 200 2000 20000
```

The server must preload `pg_stat_statements`. `run.sh` seeds the fixture for
each size, runs `workload.sh` in both modes with the counters reset in
between, then `equivalence.sh` and `explain.sh`. `workload.sh` replays the
statements in `statements.sql`, which are Diesel's text for the two store
methods, through `PREPARE`/`EXECUTE`: Diesel keeps both prepared on the
connection, so this is the same plan-cache path.

## Result (Postgres 16)

| recipients | statements before | statements after | buffers before | buffers after | |
|--:|--:|--:|--:|--:|:--|
| 200 | 200 | 1 | 604 | 598 | −1.0% |
| 2,000 | 2,000 | 1 | 6,065 | 5,944 | −2.0% |
| 20,000 | 20,000 | 1 | 60,619 | 6,853 | −88.7% |

No statement read or wrote a temp block. Files: `baseline-<n>.txt`,
`after-<n>.txt`, `explain-<n>.txt`, `equivalence-<n>.txt`.

Up to a few thousand addresses the planner keeps the primary-key index and
descends it once per array element, so the buffer count matches the per-row
form: the win there is N−1 fewer statements, round trips and pool checkouts.
At 20,000 addresses it reads the table once with a parallel sequential scan
(6,853 buffers, 500,000 rows filtered against the hashed array) instead of
20,000 index descents.

## Equivalence

`equivalence.sh` compares the set of canonical addresses that
`is_suppressed` finds (count > 0, one statement per recipient) with the rows
`is_suppressed_many` returns. Identical at every size (4, 64 and 616
suppressed distinct addresses). Which recipients `send` keeps, their order,
repeats, display names, mixed case and the error path are covered by unit
tests in `mail.rs` and by the Docker test
`mail_suppression::pg_store_filters_a_multi_recipient_send_in_one_lookup`.
