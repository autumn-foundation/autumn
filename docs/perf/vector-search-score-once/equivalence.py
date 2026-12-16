"""Emit a psql script that runs every k-NN request of the workload through the
old and the new statements and stores both result sets.

usage: python3 -I equivalence.py <before.sql> <after.sql> <seeds.tsv> <queries.tsv>

Statements are renamed o_* (before) and n_* (after). Each request i stores
its rows in res(i, variant, pos, record_id, score). Edge cases appended to
the 200 workload requests: a zero query vector (every distance NaN) under
each shape, a tenant with no rows, an exclusion list holding every seed, and
limit 1 / limit 500.
"""
import re
import sys

before, after, seeds_path, queries_path = sys.argv[1:5]


def renamed(path, prefix):
    out = []
    for line in open(path):
        if line.startswith("PREPARE knn_"):
            out.append(re.sub(r"^PREPARE (\w+)", lambda m: "PREPARE " + prefix + m.group(1), line))
    return out


seeds = [l.rstrip("\n").split("\t") for l in open(seeds_path)]
queries = [l.rstrip("\n").split("\t") for l in open(queries_path)]
print("SET plan_cache_mode = force_custom_plan;")
print("DROP TABLE IF EXISTS res; CREATE TABLE res (req int, variant text, pos int, record_id bigint, score float8);")
sys.stdout.writelines(renamed(before, "o_"))
sys.stdout.writelines(renamed(after, "n_"))
# The reference: the plainest statement of the contract, zero-norm rows and
# zero-norm queries excluded up front (vector_norm), no subquery.
REF = ("SELECT record_id, (1 - (embedding_vec <=> $2::vector))::double precision AS score "
       "FROM autumn_search_documents WHERE index_name = $1 AND embedding_vec IS NOT NULL "
       "AND vector_norm(embedding_vec) > 0 AND vector_norm($2::vector) > 0{pred} ORDER BY {order} LIMIT ${lim};")
print("PREPARE r_knn_open(text, text, bigint) AS " + REF.format(pred="", order="(embedding_vec <=> $2::vector) ASC, record_id ASC", lim=3))
print("PREPARE r_knn_t(text, text, text, bigint) AS " + REF.format(pred=" AND tenant_id = $3", order="2 DESC, record_id ASC", lim=4))
print("PREPARE r_knn_x(text, text, bigint[], bigint) AS " + REF.format(pred=" AND NOT (record_id = ANY($3))", order="2 DESC, record_id ASC", lim=4))
print("PREPARE r_knn_tx(text, text, text, bigint[], bigint) AS " + REF.format(pred=" AND tenant_id = $3 AND NOT (record_id = ANY($4))", order="2 DESC, record_id ASC", lim=5))

reqs = []
for i in range(200):
    kind = i % 4
    if kind in (0, 1):
        rid, tenant, vec = seeds[i // 2]
        if kind == 0:
            reqs.append(("knn_x", f"'articles', '{vec}', '{{{rid}}}', 10"))
        else:
            reqs.append(("knn_tx", f"'articles', '{vec}', '{tenant}', '{{{rid}}}', 10"))
    else:
        tenant, vec = queries[i // 2]
        reqs.append(("knn_t", f"'articles', '{vec}', '{tenant}', 10") if kind == 2 else ("knn_open", f"'articles', '{vec}', 10"))
zero = "[" + ",".join(["0"] * len(seeds[0][2].strip("[]").split(","))) + "]"
vec0 = queries[0][1]
every = "{" + ",".join(s[0] for s in seeds) + "}"
reqs += [
    ("knn_open", f"'articles', '{zero}', 10"),
    ("knn_t", f"'articles', '{zero}', 't01', 10"),
    ("knn_x", f"'articles', '{zero}', '{{1}}', 10"),
    ("knn_t", f"'articles', '{vec0}', 'no-such-tenant', 10"),
    ("knn_x", f"'articles', '{vec0}', '{every}', 10"),
    ("knn_open", f"'articles', '{vec0}', 1"),
    ("knn_x", f"'articles', '{vec0}', '{{1}}', 1"),
    ("knn_open", f"'articles', '{vec0}', 500"),
    ("knn_tx", f"'articles', '{vec0}', 't01', '{every}', 500"),
]
for n, (stmt, args) in enumerate(reqs):
    for variant in ("o", "n", "r"):
        print(f"CREATE TEMP TABLE r AS EXECUTE {variant}_{stmt}({args});")
        print(f"INSERT INTO res SELECT {n}, '{variant}', row_number() OVER (), record_id, score FROM r; DROP TABLE r;")
    print(f"INSERT INTO res VALUES ({n}, 'k', 0, NULL, NULL);")
print(f"SELECT {len(reqs)} AS requests;")
