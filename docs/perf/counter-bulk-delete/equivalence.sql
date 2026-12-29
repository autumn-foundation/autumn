-- Runs the old and the new form of the bulk decrement on the same random data
-- and compares every parent row. 5 shapes x 300 batches. Needs an empty database.
\set ON_ERROR_STOP on
CREATE TABLE eq_parent (id bigint PRIMARY KEY, tenant text, n bigint, parent_id bigint,
                        deleted_at timestamptz, w int, ok boolean);
CREATE TABLE eq_child (id bigint PRIMARY KEY, parent_id bigint, tenant text,
                       deleted_at timestamptz, w int, ok boolean);
CREATE TABLE eq_result (shape text, batches int DEFAULT 0, rows_changed bigint DEFAULT 0,
                        rows_different bigint DEFAULT 0, write_count_different int DEFAULT 0);

CREATE FUNCTION eq_run(shape text, child text, live text, agg text, acc text, tenant boolean)
RETURNS void LANGUAGE plpgsql AS $$
DECLARE
  ids text; old_sql text; new_sql text; old_rows bigint; new_rows bigint; diff bigint;
  own text := CASE WHEN tenant THEN ' AND eq_parent.tenant IS NOT DISTINCT FROM c.tenant' ELSE '' END;
  tenant_join text := CASE WHEN tenant THEN ' JOIN eq_parent ON eq_parent.id = c.parent_id' || own ELSE '' END;
BEGIN
  INSERT INTO eq_result(shape) VALUES (shape);
  FOR i IN 1..300 LOOP
    -- 1 to 60 ids. Some name no row, and some batches match no child at all.
    SELECT string_agg((CASE WHEN i % 25 = 0 THEN 100000 ELSE 0 END + 1 + floor(random() * 660))::bigint::text, ',')
      INTO ids FROM generate_series(1, 1 + (random() * 59)::int);
    old_sql := format('UPDATE eq_parent SET n = %1$s - (SELECT %2$s FROM %3$s AS c
        WHERE c.parent_id = eq_parent.id AND c.id IN (%4$s)%5$s%6$s)
      WHERE eq_parent.id IN (SELECT c.parent_id FROM %3$s AS c
        WHERE c.id IN (%4$s) AND c.parent_id IS NOT NULL%5$s AND c.parent_id = eq_parent.id%6$s)',
      acc, agg, child, ids, live, own);
    new_sql := format('UPDATE eq_parent SET n = %1$s - b.__value
      FROM (SELECT p.id AS __parent, f.__value
            FROM (SELECT c.parent_id AS __parent, %2$s AS __value FROM %3$s AS c%6$s
                  WHERE c.id IN (%4$s) AND c.parent_id IS NOT NULL%5$s GROUP BY c.parent_id) AS f
            JOIN eq_parent AS p ON p.id = f.__parent
            ORDER BY p.id FOR NO KEY UPDATE OF p) AS b
      WHERE eq_parent.id = b.__parent',
      acc, agg, child, ids, live, tenant_join);
    CREATE TEMP TABLE start_rows AS SELECT id, n FROM eq_parent;
    EXECUTE old_sql; GET DIAGNOSTICS old_rows = ROW_COUNT;
    CREATE TEMP TABLE old_end AS SELECT id, n FROM eq_parent;
    UPDATE eq_parent p SET n = s.n FROM start_rows s WHERE s.id = p.id;
    EXECUTE new_sql; GET DIAGNOSTICS new_rows = ROW_COUNT;
    SELECT count(*) INTO diff FROM old_end o JOIN eq_parent p USING (id)
      WHERE o.n IS DISTINCT FROM p.n;
    UPDATE eq_result r SET batches = batches + 1, rows_changed = rows_changed + new_rows,
        rows_different = rows_different + diff,
        write_count_different = write_count_different + (old_rows <> new_rows)::int
      WHERE r.shape = eq_run.shape;
    DROP TABLE start_rows, old_end;
  END LOOP;
END $$;

SELECT setseed(0.42);
-- Tenants are a, b or NULL on both sides, so matches and mismatches are common.
-- One counter in ten is NULL.
INSERT INTO eq_parent
SELECT g, (ARRAY['a','b',NULL])[1 + floor(random() * 3)],
       CASE WHEN random() < 0.1 THEN NULL ELSE floor(random() * 50) END,
       CASE WHEN random() < 0.1 THEN NULL ELSE 1 + floor(random() * 120) END,
       CASE WHEN random() < 0.2 THEN now() END,
       CASE WHEN random() < 0.1 THEN NULL ELSE floor(random() * 20) - 5 END, random() < 0.6
FROM generate_series(1, 120) g;
-- One child in ten has no parent, and some name a parent that is not there.
INSERT INTO eq_child
SELECT g, CASE WHEN random() < 0.1 THEN NULL ELSE 1 + floor(random() * 130) END,
       (ARRAY['a','b',NULL])[1 + floor(random() * 3)],
       CASE WHEN random() < 0.2 THEN now() END,
       CASE WHEN random() < 0.1 THEN NULL ELSE floor(random() * 20) - 5 END, random() < 0.6
FROM generate_series(1, 600) g;
\o /dev/null
SELECT eq_run('count', 'eq_child', '', 'COUNT(*)', 'n', false);
SELECT eq_run('count, soft delete', 'eq_child', ' AND c.deleted_at IS NULL', 'COUNT(*)', 'n', false);
SELECT eq_run('sum, filter, null counter', 'eq_child', ' AND c.deleted_at IS NULL AND (c.ok = TRUE)',
              'COALESCE(SUM(c.w), 0)::bigint', 'COALESCE(n, 0)', false);
SELECT eq_run('count, tenant', 'eq_child', '', 'COUNT(*)', 'n', true);
SELECT eq_run('self reference, tenant', 'eq_parent', ' AND c.deleted_at IS NULL', 'COUNT(*)', 'n', true);
\o
SELECT * FROM eq_result ORDER BY shape;
