-- Production-shaped autumn_job_tracking: one TTL (24 h) of tracked jobs.
-- Usage: psql -v n=1000000 -f fixture.sql
-- Schema = crates/autumn-web/migrations: 20260702000000_create_job_tracking,
-- 20260831191622_retention_sweep_indexes, 20261022120000_add_version_to_job_tracking.
SELECT setseed(0.42);
DROP TABLE IF EXISTS autumn_job_tracking;
CREATE TABLE autumn_job_tracking (
    key        TEXT        PRIMARY KEY,
    record     JSONB       NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    expires_at TIMESTAMPTZ NOT NULL
);
CREATE INDEX idx_autumn_job_tracking_expires_at ON autumn_job_tracking (expires_at);
CREATE INDEX idx_autumn_job_tracking_updated_at ON autumn_job_tracking (updated_at);
ALTER TABLE autumn_job_tracking ADD COLUMN version BIGINT NOT NULL DEFAULT 0;

-- Rows in insertion (enqueue) order over the last 24 h. The oldest 1/288
-- (five minutes) is already past its expiry, as it is when the 5-minute
-- cleanup wakes. Status mix: 92% succeeded (small JSON result), 5% failed,
-- 3% still running in the last 10 minutes. Owners: 70% users, 25% sessions,
-- 5% anonymous. Every finished job went through ~12 writes (version).
INSERT INTO autumn_job_tracking (key, record, updated_at, expires_at, version)
SELECT encode(sha256(('fixture-' || i)::bytea), 'hex'),
       jsonb_build_object(
         'status', s.status,
         'progress_pct', CASE WHEN s.status = 'running' THEN (random()*99)::int ELSE 100 END,
         'progress_message', 'Processed ' || (random()*10000)::int || ' of 10000 rows',
         'result', CASE WHEN s.status = 'succeeded'
                        THEN jsonb_build_object('rows', (random()*10000)::int,
                                                'url', '/exports/' || md5(i::text) || '.csv')
                   END,
         'error', CASE WHEN s.status = 'failed' THEN 'upstream returned 503 after 3 attempts' END,
         'owner', CASE WHEN random() < 0.70 THEN jsonb_build_object('User', 'user_' || (random()*50000)::int)
                       WHEN random() < 0.83 THEN jsonb_build_object('Session', md5('s' || i))
                       ELSE '"Anonymous"'::jsonb END,
         'updated_at', to_char(t.at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"')),
       t.at,
       t.at + interval '24 hours' - interval '5 minutes',
       CASE WHEN s.status = 'running' THEN 4 ELSE 12 END
FROM generate_series(1, :n) AS i
CROSS JOIN LATERAL (SELECT now() - interval '24 hours' + (i::float8 / :n) * interval '24 hours' AS at) AS t
CROSS JOIN LATERAL (SELECT CASE WHEN i > :n * 0.993 AND random() < 0.5 THEN 'running'
                                WHEN random() < 0.05 THEN 'failed'
                                ELSE 'succeeded' END AS status) AS s;
VACUUM ANALYZE autumn_job_tracking;
-- 3% dead tuples (autovacuum is off in the harness, as between two autovacuum runs).
UPDATE autumn_job_tracking SET version = version WHERE random() < 0.03;
ANALYZE autumn_job_tracking;
