"""Emit a psql script that runs every k-NN request of the workload through the
old and the new array-mode statements and stores both result sets.

usage: python3 -I equivalence.py <before.sql> <after.sql> <seeds.tsv> <queries.tsv>

Statements are renamed o_* (before) and n_* (after). Each request i stores its
rows in res(i, variant, pos, record_id, score). Edge cases appended to the 200
workload requests: a zero query vector under each shape, a query one element
short (width 767), an unknown tenant, an exclusion list holding every seed,
limits 1 and 500, min_score 0.99, -1 and 0 (the zero-norm score), and every
shape with min_score. equivalence.sh adds odd stored arrays to the table
first, so those requests also cover them.
"""
import re
import sys

before, after, seeds_path, queries_path = sys.argv[1:5]


def renamed(path, prefix):
    return [re.sub(r"^PREPARE (\w+)", lambda m: "PREPARE " + prefix + m.group(1), line)
            for line in open(path) if line.startswith("PREPARE knn_")]


seeds = [l.rstrip("\n").split("\t") for l in open(seeds_path)]
queries = [l.rstrip("\n").split("\t") for l in open(queries_path)]
print("SET plan_cache_mode = force_custom_plan;")
print("DROP TABLE IF EXISTS res; CREATE TABLE res (req int, variant text, pos int, record_id bigint, score float8);")
sys.stdout.writelines(renamed(before, "o_"))
sys.stdout.writelines(renamed(after, "n_"))

reqs = []
for i in range(200):
    kind = i % 4
    if kind in (0, 1):
        rid, tenant, vec = seeds[i // 2]
        if kind == 0:
            reqs.append(("knn_x", f"'articles', '{vec}', '{{{rid}}}', 768, 10"))
        else:
            reqs.append(("knn_tx", f"'articles', '{vec}', '{tenant}', '{{{rid}}}', 768, 10"))
    else:
        tenant, vec = queries[i // 2]
        if kind == 2:
            reqs.append(("knn_t", f"'articles', '{vec}', '{tenant}', 768, 10"))
        elif i % 8 == 7:
            reqs.append(("knn_open_min", f"'articles', '{vec}', 768, 0.5, 10"))
        else:
            reqs.append(("knn_open", f"'articles', '{vec}', 768, 10"))
zero = "{" + ",".join(["0"] * 768) + "}"
vec0 = queries[0][1]
short = "{" + ",".join(vec0.strip("{}").split(",")[:767]) + "}"
every = "{" + ",".join(s[0] for s in seeds) + "}"
reqs += [
    ("knn_open", f"'articles', '{zero}', 768, 10"),
    ("knn_t", f"'articles', '{zero}', 't01', 768, 10"),
    ("knn_x", f"'articles', '{zero}', '{{1}}', 768, 10"),
    ("knn_open", f"'articles', '{short}', 767, 10"),
    ("knn_t", f"'articles', '{short}', 't01', 767, 500"),
    ("knn_t", f"'articles', '{vec0}', 'no-such-tenant', 768, 10"),
    ("knn_x", f"'articles', '{vec0}', '{every}', 768, 10"),
    ("knn_open", f"'articles', '{vec0}', 768, 1"),
    ("knn_x", f"'articles', '{vec0}', '{{1}}', 768, 1"),
    ("knn_open", f"'articles', '{vec0}', 768, 500"),
    ("knn_tx", f"'articles', '{vec0}', 't01', '{every}', 768, 500"),
    ("knn_open_min", f"'articles', '{vec0}', 768, 0.99, 10"),
    ("knn_open_min", f"'articles', '{vec0}', 768, -1, 500"),
    ("knn_open_min", f"'articles', '{zero}', 768, 0, 500"),
    ("knn_t_min", f"'articles', '{vec0}', 't01', 768, 0.5, 500"),
    ("knn_t_min", f"'articles', '{zero}', 't01', 768, 0, 10"),
    ("knn_open", f"'odd', '{vec0}', 768, 500"),
    ("knn_open", f"'odd', '{short}', 767, 500"),
    ("knn_open_min", f"'odd', '{vec0}', 768, -1, 500"),
    ("knn_x", f"'odd', '{vec0}', '{{9000001}}', 768, 500"),
]
for n, (stmt, args) in enumerate(reqs):
    for variant in ("o", "n"):
        print(f"CREATE TEMP TABLE r AS EXECUTE {variant}_{stmt}({args});")
        print(f"INSERT INTO res SELECT {n}, '{variant}', row_number() OVER (), record_id, score FROM r; DROP TABLE r;")
    print(f"INSERT INTO res VALUES ({n}, 'k', 0, NULL, NULL);")
print(f"SELECT {len(reqs)} AS requests;")
