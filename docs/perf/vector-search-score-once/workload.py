"""Emit the seeded k-NN workload as psql lines on stdout.

usage: python3 -I workload.py <seeds.tsv> <queries.tsv>

seeds.tsv is `record_id<TAB>tenant<TAB>[vector]` for the seed records
(run.sh dumps them before the measured run); queries.tsv is
`tenant<TAB>[vector]` for free-text queries (an embedder's output for a
query that lands near a topic). 200 requests, limit 10, an even mix of:
  similar_to         seed read, then k-NN excluding the seed (filtered: exact scan)
  similar_to, tenant seed read under the tenant, then tenant + exclude
  similar_for        k-NN under the tenant
  similar            unfiltered k-NN (the ivfflat path)
The seed read returns the stored array; the app re-sends it as a pgvector
literal, which the seeds file already holds.
"""
import sys

seeds = [line.rstrip("\n").split("\t") for line in open(sys.argv[1])]
queries = [line.rstrip("\n").split("\t") for line in open(sys.argv[2])]
LIMIT = 10
for i in range(200):
    kind = i % 4
    if kind in (0, 1):
        rid, tenant, vec = seeds[i // 2]
        if kind == 0:
            print(f"EXECUTE seed('articles', {rid});")
            print(f"EXECUTE knn_x('articles', '{vec}', '{{{rid}}}', {LIMIT});")
        else:
            print(f"EXECUTE seed_t('articles', {rid}, '{tenant}');")
            print(f"EXECUTE knn_tx('articles', '{vec}', '{tenant}', '{{{rid}}}', {LIMIT});")
    else:
        tenant, vec = queries[i // 2]
        if kind == 2:
            print(f"EXECUTE knn_t('articles', '{vec}', '{tenant}', {LIMIT});")
        else:
            print(f"EXECUTE knn_open('articles', '{vec}', {LIMIT});")
