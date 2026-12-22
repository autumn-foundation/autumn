-- The statements of one move_down after the change. Board :board, card :card
-- at rank :cur.
BEGIN;
EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS, WAL)
SELECT "pm_cards"."id", "pm_cards"."rank", (SELECT COUNT(*) FROM "pm_cards" AS "autumn_position_list" WHERE ("autumn_position_list"."board_id" = :board) LIMIT 1) FROM "pm_cards" WHERE (("pm_cards"."board_id" = :board) AND ("pm_cards"."id" = ANY(ARRAY[:card]::bigint[])));
EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS, WAL)
SELECT "pm_cards"."id" FROM "pm_cards" WHERE ((("pm_cards"."board_id" = :board) AND ("pm_cards"."rank" >= :cur)) AND ("pm_cards"."rank" <= :cur + 1)) ORDER BY "pm_cards"."id" ASC FOR UPDATE;
EXPLAIN (ANALYZE, BUFFERS, VERBOSE, SETTINGS, WAL)
UPDATE "pm_cards" SET "rank" = CASE WHEN (("pm_cards"."id" = :card)) THEN (:cur + 1) WHEN (("pm_cards"."rank" = :cur)) THEN ("pm_cards"."rank") ELSE (("pm_cards"."rank" - 1)) END WHERE ((("pm_cards"."board_id" = :board) AND ("pm_cards"."rank" >= :cur)) AND ("pm_cards"."rank" <= :cur + 1));
ROLLBACK;
