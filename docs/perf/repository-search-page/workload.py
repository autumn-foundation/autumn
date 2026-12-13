"""Emit the seeded repository search_page workload as psql lines on stdout.

usage:
  python3 -I workload.py <vocab.txt> pages             # page statements only, to collect ids
  python3 -I workload.py <vocab.txt> <variant> <ids>    # the measured run

vocab.txt is `rank<TAB>word` per line (run.sh dumps it from the fixture).
ids is the output of the `pages` run: one `ids:{..}` line per search.

300 searches, half scoped to a tenant (Zipf over 40, as seeded) and half
across tenants. One term (60%) or two (40%, websearch AND), each a
vocabulary rank drawn log-uniform from 20..5,000, so match sets run from a
few rows to a third of the table. Page 1 (80%), page 2 (15%), pages 3-5
(5%), size 20.

`before` issues COUNT, page, hydrate per search, as the shipped codegen
does. `after` issues the page (which now carries the total) and hydrate,
plus the fallback COUNT only when the page came back empty.
"""
import math
import random
import sys

vocab_path, variant = sys.argv[1], sys.argv[2]
words = {}
with open(vocab_path) as f:
    for line in f:
        rank, word = line.rstrip("\n").split("\t")
        words[int(rank)] = word
ranks = sorted(words)
rng = random.Random(3742)


def term():
    r = int(math.exp(rng.random() * math.log(5000 - 20))) + 20
    for k in ranks:
        if k >= r:
            return words[k]
    return words[ranks[-1]]


SIZE = 20
searches = []
for _ in range(300):
    tenant = None
    if rng.random() < 0.5:
        tenant = "t%02d" % int(math.exp(rng.random() * math.log(40)))
    text = term() if rng.random() < 0.6 else term() + " " + term()
    y = rng.random()
    page = 1 if y < 0.8 else 2 if y < 0.95 else rng.randint(3, 5)
    searches.append((tenant, text, (page - 1) * SIZE))

if variant.startswith("equiv-"):
    # Edge cases on top of the workload: argv[3] holds `tenant<TAB>text<TAB>offset`
    # lines (equivalence.sh picks words from the fixture).
    with open(sys.argv[3]) as f:
        for line in f:
            tenant, text, offset = line.rstrip("\n").split("\t")
            searches.append((tenant or None, text, int(offset)))
    for tenant, text, offset in searches:
        head = f"'english', '{text}'"
        if tenant:
            head += f", '{tenant}'"
        kind = "tenant" if tenant else "plain"
        page = f"page_{kind}({head}, {SIZE}, {offset})"
        count = f"count_{kind}({head})"
        print("DROP TABLE IF EXISTS r, c;")
        print(f"CREATE TEMP TABLE r AS EXECUTE {page};")
        print(f"CREATE TEMP TABLE c AS EXECUTE {count};")
        label = f"{tenant or '*'} [{text}] @{offset}"
        ids = "coalesce((SELECT string_agg(id::text, ',' ORDER BY ctid) FROM r), '')"
        if variant == "equiv-before":
            total = "(SELECT count FROM c)"
        else:
            # what the codegen reads: the page's total, else 0 on the first page,
            # else the COUNT fallback; and every row must carry the same total
            total = (
                "(SELECT CASE WHEN count(*) > 0 AND min(total) = max(total) THEN min(total) "
                "WHEN count(*) > 0 THEN -1 "
                f"WHEN {offset} = 0 THEN 0 ELSE (SELECT count FROM c) END FROM r)"
            )
        print(f"SELECT '{label}'::text || ' => ' || {total} || '|' || {ids};")
    sys.exit(0)

ids = None
if variant != "pages":
    with open(sys.argv[3]) as f:
        ids = [line.strip()[4:] for line in f if line.startswith("ids:")]
    assert len(ids) == len(searches), (len(ids), len(searches))

for i, (tenant, text, offset) in enumerate(searches):
    head = f"'english', '{text}'"
    if tenant:
        head += f", '{tenant}'"
    kind = "tenant" if tenant else "plain"
    page = f"EXECUTE page_{kind}({head}, {SIZE}, {offset});"
    if variant == "pages":
        # The shipped page SQL with literals, folded to one `ids:{..}` line.
        where = "search_vector @@ websearch_to_tsquery('english'::regconfig, '%s') AND deleted_at IS NULL" % text
        if tenant:
            where += f" AND tenant_id = '{tenant}'"
        print(
            "SELECT 'ids:' || COALESCE((SELECT array_agg(id)::text FROM (SELECT id FROM \"posts\" WHERE "
            + where
            + f" ORDER BY ts_rank_cd(search_vector, websearch_to_tsquery('english'::regconfig, '{text}')) DESC, id DESC"
            + f" LIMIT {SIZE} OFFSET {offset}) p), '{{}}');"
        )
        continue
    hyd_args = f"'{ids[i]}'::bigint[]" + (f", '{tenant}'" if tenant else "")
    empty = ids[i] == "{}"
    if variant == "before":
        print(f"EXECUTE count_{kind}({head});")
        print(page)
        if not empty:
            print(f"EXECUTE hydrate_{kind}({hyd_args});")
    else:
        print(page)
        if empty:
            print(f"EXECUTE count_{kind}({head});")
        else:
            print(f"EXECUTE hydrate_{kind}({hyd_args});")
