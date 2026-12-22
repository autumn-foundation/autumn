-- The statements of one move_down before the change. Board :board, card :card
-- at rank :cur.
BEGIN;
EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS, WAL)
SELECT "pm_cards"."id", "pm_cards"."rank" FROM "pm_cards" WHERE ("pm_cards"."board_id" = :board) ORDER BY "pm_cards"."id" ASC FOR UPDATE;
EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS, WAL)
UPDATE "pm_cards" SET "rank" = ("pm_cards"."rank" - 1) WHERE ((("pm_cards"."board_id" = :board) AND ("pm_cards"."rank" > :cur)) AND ("pm_cards"."rank" <= :cur + 1));
EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS, WAL)
UPDATE "pm_cards" SET "rank" = :cur + 1 WHERE ("pm_cards"."id" = :card);
ROLLBACK;
