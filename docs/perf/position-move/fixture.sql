-- Kanban fixture for position_move_profile.rs. {CARDS} cards, about one board
-- for each 40 cards. The DDL is what
--   autumn generate scaffold Board name:String
--   autumn generate scaffold Card title:String description:Option<Text> \
--     board:references rank:position{scope:board_id}
-- writes: the table, both indexes, and the position triggers.
DROP TABLE IF EXISTS pm_cards, pm_boards CASCADE;
DROP FUNCTION IF EXISTS pm_cards_rank_assign, pm_cards_rank_compact, pm_cards_rank_rescope;
CREATE TABLE pm_boards (id BIGSERIAL PRIMARY KEY, name TEXT NOT NULL);
CREATE TABLE pm_cards (
    id BIGSERIAL PRIMARY KEY,
    title TEXT NOT NULL,
    description TEXT NULL,
    board_id BIGINT NOT NULL REFERENCES pm_boards(id),
    rank BIGINT NOT NULL DEFAULT 0
);

SELECT setseed(0.42);

-- Board sizes are a power law: most boards hold 8 to 60 cards, and the
-- largest (a backlog that is never archived) holds 5,000.
CREATE TEMP TABLE sizes AS
WITH n AS (SELECT GREATEST({CARDS} / 40, 10)::bigint AS boards),
raw AS (
    SELECT b, LEAST(5000, ceil(8 * power((b - 0.5) / n.boards, -0.8)))::bigint AS size
    FROM n, generate_series(1, n.boards) AS b
)
SELECT b, size FROM raw;
INSERT INTO pm_boards (id, name) SELECT b, 'Board ' || b FROM sizes ORDER BY b;
SELECT setval('pm_boards_id_seq', (SELECT MAX(b) FROM sizes));

-- Cards of all boards are created interleaved over time, so one board's rows
-- are spread over the heap. Ranks are a random permutation of 0..size-1: the
-- list was reordered since. 30% of descriptions are NULL.
INSERT INTO pm_cards (title, description, board_id, rank)
SELECT 'Card ' || b || '/' || pos,
       CASE WHEN r2 < 0.3 THEN NULL
            ELSE repeat(md5(b::text || pos::text) || ' ', 2 + (r2 * 12)::int) END,
       b, pos
FROM (
    SELECT s.b, row_number() OVER (PARTITION BY s.b ORDER BY random()) - 1 AS pos,
           random() AS created, random() AS r2
    FROM sizes s, generate_series(1, s.size)
) c
ORDER BY created;
DROP TABLE sizes;

CREATE INDEX idx_pm_cards_board_id ON pm_cards (board_id);
CREATE INDEX idx_pm_cards_board_id_rank ON pm_cards (board_id, rank);
VACUUM (ANALYZE) pm_boards, pm_cards;
-- Edits since the last vacuum: 5% dead tuples.
UPDATE pm_cards SET title = title || ' (edited)' WHERE id % 20 = 7;

CREATE FUNCTION pm_cards_rank_assign() RETURNS TRIGGER AS $$
BEGIN
  PERFORM pg_advisory_xact_lock(hashtext('pm_cards_rank_assign'), hashtext(NEW."board_id"::text));
  NEW."rank" := COALESCE((SELECT MAX("rank") + 1 FROM "pm_cards" WHERE "board_id" = NEW."board_id"), 0);
  RETURN NEW;
END;
$$ LANGUAGE plpgsql;
CREATE TRIGGER pm_cards_rank_assign_trg BEFORE INSERT ON "pm_cards" FOR EACH ROW EXECUTE FUNCTION pm_cards_rank_assign();
CREATE FUNCTION pm_cards_rank_compact() RETURNS TRIGGER AS $$
BEGIN
  PERFORM pg_advisory_xact_lock(hashtext('pm_cards_rank_assign'), hashtext(OLD."board_id"::text));
    UPDATE "pm_cards" SET "rank" = "rank" - 1 WHERE "board_id" = OLD."board_id" AND "rank" > OLD."rank";
  RETURN OLD;
END;
$$ LANGUAGE plpgsql;
CREATE TRIGGER pm_cards_rank_compact_trg AFTER DELETE ON "pm_cards" FOR EACH ROW EXECUTE FUNCTION pm_cards_rank_compact();
CREATE FUNCTION pm_cards_rank_rescope() RETURNS TRIGGER AS $$
BEGIN
  IF hashtext(OLD."board_id"::text) <= hashtext(NEW."board_id"::text) THEN
    PERFORM pg_advisory_xact_lock(hashtext('pm_cards_rank_assign'), hashtext(OLD."board_id"::text));
    PERFORM pg_advisory_xact_lock(hashtext('pm_cards_rank_assign'), hashtext(NEW."board_id"::text));
  ELSE
    PERFORM pg_advisory_xact_lock(hashtext('pm_cards_rank_assign'), hashtext(NEW."board_id"::text));
    PERFORM pg_advisory_xact_lock(hashtext('pm_cards_rank_assign'), hashtext(OLD."board_id"::text));
  END IF;
  UPDATE "pm_cards" SET "rank" = "rank" - 1 WHERE "board_id" = OLD."board_id" AND "rank" > OLD."rank";
  NEW."rank" := COALESCE((SELECT MAX("rank") + 1 FROM "pm_cards" WHERE "board_id" = NEW."board_id"), 0);
  RETURN NEW;
END;
$$ LANGUAGE plpgsql;
CREATE TRIGGER pm_cards_rank_rescope_trg BEFORE UPDATE OF "board_id" ON "pm_cards" FOR EACH ROW WHEN (NEW."board_id" IS DISTINCT FROM OLD."board_id") EXECUTE FUNCTION pm_cards_rank_rescope();
ANALYZE pm_cards;
CHECKPOINT;
