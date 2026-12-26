-- Production-shaped autumn_jobs. Seeded (setseed), so every build is the same.
-- :perday  jobs finished per day. Seven days of history (98% completed, 1% failed,
--          1% discarded), the window the dashboard shows.
-- Plus a healthy live queue: :perday / 5 delayed rows due over the next 3 days
-- (reminders, trials that end), :ready ready rows, 16 running rows.
-- Payloads: 70% about 200 bytes, 25% about 1.2 kB, 5% about 8 kB (stored in TOAST).
-- VACUUM last ran 8 hours ago: autovacuum waits for 20% of the table to be dead,
-- which a table with 7 days of history reaches about every 0.7 days. The rows since
-- then went through enqueued, running and finished, so their dead versions are still there.
SELECT setseed(0.42);
-- bytea, stored uncompressed: substr() then reads only its slice.
CREATE TEMP TABLE pool (t bytea STORAGE EXTERNAL);
INSERT INTO pool
  SELECT string_agg(decode(md5(random()::text), 'hex'), '') FROM generate_series(1, 65536);

CREATE FUNCTION pg_temp.payload(g bigint) RETURNS jsonb LANGUAGE sql VOLATILE AS $$
  SELECT jsonb_build_object('user_id', g % 5000, 'body',
           encode(substr((SELECT t FROM pool), 1 + floor(random() * 1000000)::int,
                         CASE WHEN g % 20 = 0 THEN 4000 WHEN g % 4 = 1 THEN 600 ELSE 80 END), 'hex'))
$$;
CREATE FUNCTION pg_temp.job_name(g bigint) RETURNS text LANGUAGE sql VOLATILE AS $$
  SELECT (ARRAY['mail.deliver','webhook.send','report.build','thumb.render','sync.pull',
                'index.update','billing.charge','digest.send','cleanup.tmp','audit.export'])
           [1 + floor(power(random(), 2) * 10)::int]
$$;

-- Delayed rows were enqueued evenly over the last day, so on disk they lie between
-- the jobs that ran at once.
CREATE TEMP TABLE delayed AS
  SELECT g, now() - interval '1 day' * random() AS t,
         now() + interval '1 hour' + interval '3 days' * random() AS due
  FROM generate_series(1, :perday / 5) g;
ALTER TABLE delayed ADD COLUMN recent boolean;
UPDATE delayed SET recent = t >= now() - interval '8 hours';

-- Everything enqueued up to 8 hours ago, then VACUUM.
INSERT INTO autumn_jobs (id, name, payload, status, attempt, enqueued_at, run_at,
                         started_at, finished_at, last_error)
SELECT md5(k || g), CASE k WHEN 'd' THEN 'reminder.send' ELSE pg_temp.job_name(g) END,
       pg_temp.payload(g),
       CASE WHEN k = 'd' THEN 'enqueued' WHEN g % 100 = 7 THEN 'failed'
            WHEN g % 100 = 8 THEN 'discarded' ELSE 'completed' END,
       CASE WHEN k = 'h' AND g % 100 IN (7, 8) THEN 5 ELSE 1 END, t, coalesce(due, t),
       CASE k WHEN 'h' THEN t + interval '50 ms' END, CASE k WHEN 'h' THEN t + interval '250 ms' END,
       CASE WHEN k = 'h' AND g % 100 IN (7, 8)
            THEN 'upstream returned 503 Service Unavailable: ' || repeat('retry later; ', 10) END
FROM (SELECT 'h' AS k, g, now() - interval '7 days'
              + interval '6 days 16 hours' * (g::float8 / (:perday * 20 / 3)) AS t,
             NULL::timestamptz AS due
      FROM generate_series(1, :perday * 20 / 3) g
      UNION ALL
      SELECT 'd', g, t, due FROM delayed WHERE NOT recent
      ORDER BY t) s;
VACUUM (ANALYZE) autumn_jobs;

-- The last 8 hours. The rows that are due go through the queue's own states.
INSERT INTO autumn_jobs (id, name, payload, status, enqueued_at, run_at)
SELECT md5(k || g), CASE k WHEN 'd' THEN 'reminder.send' ELSE pg_temp.job_name(g) END,
       pg_temp.payload(g), 'enqueued', t, coalesce(due, t)
FROM (SELECT 'n' AS k, g, now() - interval '8 hours'
              + interval '8 hours' * (g::float8 / (:perday / 3)) - interval '1 second' AS t,
             NULL::timestamptz AS due
      FROM generate_series(1, :perday / 3) g
      UNION ALL
      SELECT 'd', g, t, due FROM delayed WHERE recent
      ORDER BY t) s;
UPDATE autumn_jobs SET status = 'running', started_at = run_at + interval '50 ms',
       claimed_by = 'w', claimed_at = run_at + interval '50 ms'
WHERE status = 'enqueued' AND run_at <= now();
UPDATE autumn_jobs SET status = CASE WHEN hashtext(id) % 100 = 7 THEN 'failed' ELSE 'completed' END,
       finished_at = started_at + interval '200 ms', claimed_by = NULL, claimed_at = NULL,
       last_error = CASE WHEN hashtext(id) % 100 = 7 THEN 'upstream returned 503' END
WHERE status = 'running';

INSERT INTO autumn_jobs (id, name, payload, status, enqueued_at, run_at)
SELECT md5('r' || g), pg_temp.job_name(g), pg_temp.payload(g), 'enqueued', t, t
FROM (SELECT g, now() - interval '100 ms' * (:ready - g) AS t FROM generate_series(1, :ready) g) s;
-- claimed_at is in the future: a live worker's heartbeat keeps stale recovery away.
INSERT INTO autumn_jobs (id, name, payload, status, enqueued_at, run_at, started_at,
                         claimed_by, claimed_at)
SELECT md5('w' || g), pg_temp.job_name(g), pg_temp.payload(g), 'running', now(), now(), now(),
       'w', now() + interval '1 day'
FROM generate_series(1, 16) g;
