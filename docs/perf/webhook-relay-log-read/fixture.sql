-- History around the seeded subscriptions (loaded by run.sh from gen.py's
-- subs.tsv): 1,000,000 delivery logs over 30 days with random UUID ids, as
-- `delivery_id_for_message` and `dispatch` make them (97.5% 2xx, 1%
-- retrying, 1% DLQ, 0.5% pending), and 3% of subscriptions updated once with
-- no VACUUM, as failure counters move between autovacuum runs.
SELECT setseed(0.4242);
INSERT INTO autumn_webhook_deliveries
SELECT md5('hist' || g)::uuid::text,
       s.id,
       'order.created',
       '{"id":"evt_hist","note":"' || repeat('h', 700) || '"}',
       '{"content-type":"application/json"}',
       CASE WHEN r < 0.975 THEN 200 WHEN r < 0.985 THEN 500 WHEN r < 0.995 THEN 503 ELSE NULL END,
       CASE WHEN r < 0.975 THEN 'ok' WHEN r < 0.995 THEN 'error' ELSE NULL END,
       (random() * 400)::bigint,
       CASE WHEN r < 0.975 THEN 1 ELSE 2 END,
       5,
       r >= 0.985 AND r < 0.995,
       CASE WHEN r >= 0.975 AND r < 0.995 THEN 'server returned status: 500' ELSE NULL END,
       1763510400000 + (g::bigint * 2592)
  FROM (SELECT g, random() AS r, 1 + (random() * (:n - 1))::int AS k FROM generate_series(1, 1000000) g) x
  JOIN (SELECT id, row_number() OVER (ORDER BY id) AS k FROM autumn_webhook_subscriptions) s USING (k);
UPDATE autumn_webhook_subscriptions SET consecutive_failures = consecutive_failures
 WHERE status = 'active' AND random() < 0.03;
