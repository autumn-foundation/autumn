-- Lease lock poll harness fixture: the lease table of a fleet that runs
-- 64 named LeaseLocks (crates/autumn-web/src/lock/lease.rs).
--
-- Rows stay after release, so the table holds every name ever locked. Each
-- name has a generation history (how many grants it has had). 40 names are
-- released (owner NULL), 16 expired with an owner (a holder that died), and
-- 8 are held. The hot name, `reports.nightly`, is held for the whole run by
-- a holder that renews it (run.sh). Every row is then updated once with no
-- VACUUM, so the heap carries the dead versions a renew-heavy table has
-- between two autovacuums. Deterministic: setseed(0.42).
\set ON_ERROR_STOP 1
CREATE EXTENSION IF NOT EXISTS pg_stat_statements;
DROP TABLE IF EXISTS autumn_lease_locks;
\i :migration
SELECT setseed(0.42) \gset
INSERT INTO autumn_lease_locks (name, owner, generation, expires_at, acquired_at)
SELECT CASE WHEN g = 1 THEN 'reports.nightly' ELSE 'lock.' || g END,
       CASE WHEN g <= 8 THEN 'host-' || g || ':4242#' || g
            WHEN g <= 24 THEN 'dead-' || g || ':1#1'
            ELSE NULL END,
       CASE WHEN g = 1 THEN 812 ELSE 1 + floor(random() * 5000)::bigint END,
       CASE WHEN g <= 8 THEN now() + interval '30 seconds'
            ELSE now() - (random() * interval '7 days') END,
       now() - interval '1 hour' - (random() * interval '30 days')
FROM generate_series(1, 64) AS g;
-- One renew of every live lease and one release of every released one,
-- with no VACUUM: the dead versions a busy table carries.
UPDATE autumn_lease_locks SET expires_at = expires_at + interval '0 seconds';
ANALYZE autumn_lease_locks;
