-- Seeds _autumn_version_history with :n production-shaped rows.
-- usage: psql -v n=<rows> -v lag=<0..1> -v variant_ddl='<extra DDL>' -f fixture.sql
-- The DDL is crates/autumn-web/migrations/20260526000000_create_version_history/up.sql.
\set ON_ERROR_STOP 1
DROP TABLE IF EXISTS _autumn_version_history;
CREATE TABLE _autumn_version_history (
    id          BIGSERIAL   PRIMARY KEY,
    table_name  TEXT        NOT NULL,
    tenant_id   TEXT,
    record_id   BIGINT      NOT NULL,
    op          TEXT        NOT NULL CHECK (op IN ('insert', 'update', 'delete')),
    actor       TEXT        NOT NULL DEFAULT 'system',
    request_id  TEXT,
    changes     JSONB       NOT NULL DEFAULT '[]',
    recorded_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE INDEX idx_autumn_version_history_record
    ON _autumn_version_history (table_name, record_id, recorded_at ASC);
CREATE INDEX idx_autumn_version_history_tenant_record
    ON _autumn_version_history (table_name, tenant_id, record_id, recorded_at ASC);
CREATE INDEX idx_autumn_version_history_time
    ON _autumn_version_history (table_name, recorded_at ASC);
CREATE INDEX idx_autumn_version_history_actor
    ON _autumn_version_history (actor, recorded_at DESC);

-- Four #[versioned] tables. comments and invoices are tenant_scoped (tenant_id
-- set), posts and users are not (tenant_id NULL): 45% NULL tenant_id.
--   posts 30%, comments 40% (tenant), users 15%, invoices 15% (tenant).
-- Per table, a record's history length is skewed: record_id = floor(R * u^3)
-- concentrates rows on few hot records (a long-lived post edited hundreds of
-- times) while most records have 1-3 rows. The first row of a record is its
-- insert, a few percent of records end in a delete.
-- Tenants: 300, Zipf-like (floor(300 * u^2)). Actors: 30% 'system', the rest
-- 'user:<k>' over 25k users, skewed. request_id NULL for 'system' rows.
-- changes: 3-8 column diffs, ~250-700 bytes of JSONB, stored inline.
-- recorded_at spans two years and rises with id, as NOW() does.
SELECT setseed(0.4242);
CREATE TEMP TABLE seed AS
SELECT g, table_name, record_id,
       -- A record belongs to one tenant for its whole life.
       CASE WHEN table_name IN ('comments', 'invoices') THEN 'tenant-' ||
            (1 + floor(300 * ((abs(hashint8(record_id)) % 10000) / 10000.0) ^ 2))::int END AS tenant_id,
       r3, r5
FROM (SELECT g, table_name, 1 + floor((:n / 3.0) * r2 ^ 3)::bigint AS record_id, r3, r5
      FROM (SELECT g,
                   CASE WHEN r1 < 0.30 THEN 'posts' WHEN r1 < 0.70 THEN 'comments'
                        WHEN r1 < 0.85 THEN 'users' ELSE 'invoices' END AS table_name,
                   random() AS r2, random() AS r3, random() AS r5
            FROM (SELECT g, random() AS r1 FROM generate_series(1, :n) g) a) b) c;

-- The first row of each (table, record) is its insert; ~3% of records with
-- more than one row end in a delete.
CREATE TEMP TABLE seq AS
SELECT s.*,
       row_number() OVER w AS nth, count(*) OVER (PARTITION BY table_name, record_id) AS len
FROM seed s WINDOW w AS (PARTITION BY table_name, record_id ORDER BY g);
CREATE TEMP VIEW rows_to_load AS
SELECT g, table_name, tenant_id, record_id,
       CASE WHEN nth = 1 THEN 'insert'
            WHEN nth = len AND abs(hashint8(record_id)) % 33 = 0 THEN 'delete'
            ELSE 'update' END AS op,
       CASE WHEN r3 < 0.30 THEN 'system' ELSE 'user:' || (1 + floor(25000 * r5 ^ 2))::int END AS actor,
       CASE WHEN r3 < 0.30 THEN NULL ELSE md5(g::text) END AS request_id,
       (SELECT jsonb_agg(jsonb_build_object(
                 'column', 'col_' || c,
                 'before', repeat(md5((g * 7 + c)::text), 1 + (c % 2)),
                 'after',  repeat(md5((g * 13 + c)::text), 1 + (c % 2)),
                 'sensitive', false))
          FROM generate_series(1, 3 + (g % 6)) c) AS changes,
       timestamptz '2024-11-01 00:00:00+00' + (g::float8 / :n) * interval '730 days' AS recorded_at
FROM seq;
-- The table is append-only (no public UPDATE/DELETE), so it carries no dead
-- tuples. Insert-driven autovacuum (PG13+) runs once inserts since the last
-- vacuum pass 1,000 + 20% of reltuples, so on average the newest ~10% of rows
-- sit on pages the visibility map does not yet mark all-visible. Load 1-lag,
-- VACUUM, load the newest lag fraction, ANALYZE only. VM_LAG=0 vacuums all.
INSERT INTO _autumn_version_history
  (table_name, tenant_id, record_id, op, actor, request_id, changes, recorded_at)
SELECT table_name, tenant_id, record_id, op, actor, request_id, changes, recorded_at
FROM rows_to_load WHERE g <= :n * (1 - :lag) ORDER BY g;
VACUUM (ANALYZE) _autumn_version_history;
INSERT INTO _autumn_version_history
  (table_name, tenant_id, record_id, op, actor, request_id, changes, recorded_at)
SELECT table_name, tenant_id, record_id, op, actor, request_id, changes, recorded_at
FROM rows_to_load WHERE g > :n * (1 - :lag) ORDER BY g;
ANALYZE _autumn_version_history;
:variant_ddl
CHECKPOINT;
