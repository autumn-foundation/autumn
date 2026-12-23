-- Production-shaped autumn_jobs. Seeded (setseed), so every build is the same.
-- :hist     finished rows (97% completed, 3% failed) over the last 7 days
-- :blocked  ready rows of one concurrency-limited job name (limit 2)
-- :keys     distinct concurrency keys of those rows. 0 = one shared pool (NULL key).
--           Otherwise the row counts per key follow a power law, like tenants do.
--           The busiest fifth of the keys have both slots running.
-- Plus: 20,000 unlimited ready rows (10 names), 20,000 future rows,
-- 30 running unlimited jobs. claimed_at of a running row is in the future, so that
-- stale-claim recovery never takes it: in production the heartbeat renews it.
SELECT setseed(0.42);
INSERT INTO autumn_jobs (id, name, payload, status, attempt, enqueued_at, run_at,
                         started_at, finished_at, queue)
SELECT 'h' || g,
       (ARRAY['mail.deliver','webhook.send','report.build','thumb.render','sync.pull',
              'index.update','billing.charge','digest.send','cleanup.tmp','audit.export'])
         [1 + floor(power(random(), 2) * 10)::int],
       jsonb_build_object('n', g, 'pad', repeat('x', 60 + (random() * 120)::int)),
       CASE WHEN random() < 0.97 THEN 'completed' ELSE 'failed' END,
       1 + (random() < 0.05)::int,
       now() - interval '7 days' * (g::float8 / :hist),
       now() - interval '7 days' * (g::float8 / :hist),
       now() - interval '7 days' * (g::float8 / :hist),
       now() - interval '7 days' * (g::float8 / :hist) + interval '200 ms',
       'default'
FROM generate_series(1, :hist) g;

INSERT INTO autumn_jobs (id, name, payload, status, run_at, enqueued_at, queue,
                         concurrency_key, concurrency_limit)
SELECT 's' || g, 'mail.deliver', jsonb_build_object('to', 'u' || g || '@example.test'),
       'enqueued', now() - interval '2 hours' + interval '1 ms' * g,
       now() - interval '2 hours', 'default',
       CASE WHEN :keys > 0 THEN
         'tenant:' || CASE WHEN g <= :keys THEN g
                           ELSE 1 + floor(power(random(), 3) * :keys)::int END
       END, 2
FROM generate_series(1, :blocked) g;
INSERT INTO autumn_jobs (id, name, status, run_at, started_at, claimed_by, claimed_at,
                         queue, concurrency_key, concurrency_limit)
SELECT 'sr' || k || '-' || s, 'mail.deliver', 'running', now() - interval '3 hours', now(),
       'worker-x', now() + interval '1 day', 'default', CASE WHEN :keys > 0 THEN 'tenant:' || k END, 2
FROM generate_series(1, GREATEST(1, :keys / 5)) k, generate_series(1, 2) s;

INSERT INTO autumn_jobs (id, name, payload, status, run_at, enqueued_at, queue)
SELECT 'r' || g,
       (ARRAY['webhook.send','report.build','thumb.render','sync.pull','index.update',
              'billing.charge','digest.send','cleanup.tmp','audit.export','sitemap.build'])
         [1 + (g % 10)],
       jsonb_build_object('n', g), 'enqueued',
       now() - interval '30 minutes' + interval '50 ms' * g, now() - interval '30 minutes',
       'default'
FROM generate_series(1, 20000) g;

INSERT INTO autumn_jobs (id, name, status, run_at, queue)
SELECT 'f' || g, 'digest.send', 'enqueued', now() + interval '1 hour' + interval '1 second' * g, 'default'
FROM generate_series(1, 20000) g;

INSERT INTO autumn_jobs (id, name, status, run_at, started_at, claimed_by, claimed_at, queue)
SELECT 'run' || g, 'report.build', 'running', now() - interval '1 hour', now(),
       'worker-y', now() + interval '1 day', 'default'
FROM generate_series(1, 30) g;

VACUUM ANALYZE autumn_jobs;
