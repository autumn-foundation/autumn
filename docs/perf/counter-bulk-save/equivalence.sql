-- Apply the same random deltas parent by parent and as one batch, and compare
-- every row. Parents that are not there, NULL tenants, NULL counters, negative
-- deltas and parents named for two tenants are in the data.
\set ON_ERROR_STOP on
SELECT setseed(0.7);
DROP TABLE IF EXISTS eq_a, eq_b;
CREATE TABLE eq_a (id BIGINT PRIMARY KEY, tenant_id TEXT, n BIGINT);
INSERT INTO eq_a SELECT g, CASE WHEN g % 7 = 0 THEN NULL ELSE 't' || g % 3 END,
                        CASE WHEN g % 11 = 0 THEN NULL ELSE g END
FROM generate_series(1, 2000) g;
CREATE TABLE eq_b (LIKE eq_a INCLUDING ALL);
INSERT INTO eq_b SELECT * FROM eq_a;
DO $$
DECLARE
    p BIGINT[]; d BIGINT[]; t TEXT[];
    rows_a BIGINT; rows_b BIGINT; hit BIGINT; bad BIGINT := 0; wrote BIGINT := 0;
BEGIN
    FOR round IN 1..1000 LOOP
        -- One delta for each (parent, tenant), in parent order.
        SELECT array_agg(parent ORDER BY parent, tenant), array_agg(delta ORDER BY parent, tenant),
               array_agg(tenant ORDER BY parent, tenant)
        INTO p, d, t
        FROM (SELECT DISTINCT ON (parent, tenant) parent, tenant, 1 + floor(random() * 9)::bigint - 5 AS delta
              FROM (SELECT 1 + floor(random() * 2200)::bigint AS parent,
                           CASE WHEN random() < 0.2 THEN NULL ELSE 't' || floor(random() * 3) END AS tenant
                    FROM generate_series(1, 1 + floor(random() * 300)::int)) x) y;
        rows_a := 0;
        FOR i IN 1..cardinality(p) LOOP
            IF round % 2 = 0 THEN
                UPDATE eq_a SET n = COALESCE(n, 0) + d[i]
                WHERE eq_a.id = p[i] AND CAST(eq_a.tenant_id AS TEXT) IS NOT DISTINCT FROM t[i];
            ELSIF i = 1 OR p[i] <> p[i - 1] THEN
                UPDATE eq_a SET n = n + d[i] WHERE eq_a.id = p[i];
            END IF;
            IF round % 2 = 0 OR i = 1 OR p[i] <> p[i - 1] THEN
                GET DIAGNOSTICS hit = ROW_COUNT;
                rows_a := rows_a + hit;
            END IF;
        END LOOP;
        IF round % 2 = 0 THEN
            UPDATE eq_b SET n = COALESCE(n, 0) + b.__value
            FROM (SELECT bp.id AS __parent, bd.__value
                  FROM unnest(p, d, t) AS bd(__parent, __value, __tenant)
                  JOIN eq_b AS bp ON bp.id = bd.__parent
                   AND CAST(bp.tenant_id AS TEXT) IS NOT DISTINCT FROM bd.__tenant
                  ORDER BY bp.id FOR NO KEY UPDATE OF bp) AS b
            WHERE eq_b.id = b.__parent;
        ELSE
            SELECT array_agg(a ORDER BY a), array_agg(b ORDER BY a) INTO p, d
            FROM (SELECT DISTINCT ON (a) a, b FROM unnest(p, d) WITH ORDINALITY u(a, b, o) ORDER BY a, o) z;
            UPDATE eq_b SET n = n + b.__value
            FROM (SELECT bp.id AS __parent, bd.__value
                  FROM unnest(p, d) AS bd(__parent, __value)
                  JOIN eq_b AS bp ON bp.id = bd.__parent
                  ORDER BY bp.id FOR NO KEY UPDATE OF bp) AS b
            WHERE eq_b.id = b.__parent;
        END IF;
        GET DIAGNOSTICS rows_b = ROW_COUNT;
        wrote := wrote + rows_b;
        IF rows_a <> rows_b THEN bad := bad + 1; END IF;
    END LOOP;
    RAISE NOTICE '1000 batches, % rows written, % batches with another row count', wrote, bad;
END $$;
SELECT count(*) AS rows, count(*) FILTER (WHERE a.n IS DISTINCT FROM b.n) AS different,
       count(*) FILTER (WHERE a.n IS NULL) AS still_null
FROM eq_a a JOIN eq_b b USING (id);
