"""Emit the seeded array-mode k-NN workload as psql lines on stdout.

usage: python3 -I workload.py <seeds.tsv> <queries.tsv>

seeds.tsv is `record_id<TAB>tenant<TAB>{vector}` for the seed records
(inputs.sh dumps them); queries.tsv is `tenant<TAB>{vector}` for free-text
queries. 200 requests, limit 10, an even mix of:
  similar_to         seed read, then k-NN excluding the seed
  similar_to, tenant seed read under the tenant, then tenant + exclude
  similar_for        k-NN under the tenant
  similar            unfiltered k-NN; every second one with min_score 0.5
Width 768 is the query vector's length, which the store binds.
"""
import sys

seeds = [line.rstrip("\n").split("\t") for line in open(sys.argv[1])]
queries = [line.rstrip("\n").split("\t") for line in open(sys.argv[2])]
LIMIT = 10
for i in range(200):
    kind = i % 4
    if kind in (0, 1):
        rid, tenant, vec = seeds[i // 2]
        width = len(vec.strip("{}").split(","))
        if kind == 0:
            print(f"EXECUTE seed('articles', {rid});")
            print(f"EXECUTE knn_x('articles', '{vec}', '{{{rid}}}', {width}, {LIMIT});")
        else:
            print(f"EXECUTE seed_t('articles', {rid}, '{tenant}');")
            print(f"EXECUTE knn_tx('articles', '{vec}', '{tenant}', '{{{rid}}}', {width}, {LIMIT});")
    else:
        tenant, vec = queries[i // 2]
        width = len(vec.strip("{}").split(","))
        if kind == 2:
            print(f"EXECUTE knn_t('articles', '{vec}', '{tenant}', {width}, {LIMIT});")
        elif i % 8 == 7:
            print(f"EXECUTE knn_open_min('articles', '{vec}', {width}, 0.5, {LIMIT});")
        else:
            print(f"EXECUTE knn_open('articles', '{vec}', {width}, {LIMIT});")
