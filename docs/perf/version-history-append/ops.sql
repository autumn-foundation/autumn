-- Deterministic workload, drawn from the fixture before any variant DDL.
-- reads: 2,000 version_history() calls. The record is drawn by picking a
--   random existing history row, so a record is viewed in proportion to its
--   history length (hot records are the ones people open). 80% use
--   VersionFilter::default(), 20% VersionFilter::between() over a 90-day
--   window. Tenant-scoped tables bind the record's tenant, the others NULL,
--   exactly as the generated repository does.
-- writes: 10,000 appends, one per #[versioned] repository write: 60% update
--   and 5% delete of an existing record (drawn the same way), 35% insert of a
--   new record (record_id past the table's max).
\set ON_ERROR_STOP 1
SELECT setseed(0.1717);
DROP TABLE IF EXISTS ledger_ops_read, ledger_ops_write;
CREATE TABLE ledger_ops_read AS
SELECT k, h.table_name, h.record_id, h.tenant_id,
       CASE WHEN f < 0.2 THEN h.recorded_at - interval '45 days' END AS t_from,
       CASE WHEN f < 0.2 THEN h.recorded_at + interval '45 days' END AS t_to
FROM (SELECT k, 1 + floor(random() * (SELECT max(id) FROM _autumn_version_history))::bigint AS pick,
             random() AS f
      FROM generate_series(1, 2000) k) d
JOIN _autumn_version_history h ON h.id = d.pick;

CREATE TABLE ledger_ops_write AS
WITH d AS (
  SELECT k, 1 + floor(random() * (SELECT max(id) FROM _autumn_version_history))::bigint AS pick,
         random() AS f, random() AS a, random() AS b
  FROM generate_series(1, 10000) k
), mx AS (SELECT table_name, max(record_id) AS m FROM _autumn_version_history GROUP BY table_name)
SELECT d.k, h.table_name,
       CASE WHEN d.f < 0.35 THEN mx.m + d.k ELSE h.record_id END AS record_id,
       CASE WHEN h.table_name IN ('comments', 'invoices') THEN
            CASE WHEN d.f < 0.35 THEN 'tenant-' || (1 + floor(300 * d.b ^ 2))::int ELSE h.tenant_id END
       END AS tenant_id,
       CASE WHEN d.f < 0.35 THEN 'insert' WHEN d.f < 0.40 THEN 'delete' ELSE 'update' END AS op,
       CASE WHEN d.a < 0.30 THEN 'system' ELSE 'user:' || (1 + floor(25000 * d.b ^ 2))::int END AS actor,
       CASE WHEN d.a < 0.30 THEN NULL ELSE md5('w' || d.k) END AS request_id,
       (SELECT jsonb_agg(jsonb_build_object('column', 'col_' || c,
                 'before', repeat(md5((d.k * 7 + c)::text), 1 + (c % 2)),
                 'after',  repeat(md5((d.k * 13 + c)::text), 1 + (c % 2)), 'sensitive', false))
          FROM generate_series(1, 3 + (d.k % 6)) c)::text AS changes
FROM d JOIN _autumn_version_history h ON h.id = d.pick JOIN mx ON mx.table_name = h.table_name;
