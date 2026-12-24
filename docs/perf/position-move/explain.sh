#!/usr/bin/env bash
# Plans of one move_down, 10 places from the top, on the board nearest to each
# size. Run it on the database that position_move_profile left (its last tier).
# Usage: explain.sh <before|after>. Needs PG* env.
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
for size in 60 500 5000; do
  read -r board card n < <(psql -X -At -F ' ' -c "
    SELECT b.board_id, c.id, b.n
    FROM (SELECT board_id, COUNT(*) AS n FROM pm_cards GROUP BY board_id
          ORDER BY abs(COUNT(*) - $size), board_id LIMIT 1) b
    JOIN pm_cards c ON c.board_id = b.board_id AND c.rank = 10")
  psql -X -q -c 'VACUUM (ANALYZE) pm_cards' -c 'CHECKPOINT'
  echo "=== board of $n cards"
  psql -X -At -v ON_ERROR_STOP=1 -v board="$board" -v card="$card" -v cur=10 -f "$HERE/explain-$1.sql"
done
