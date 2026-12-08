"""Emit the seeded search workload as EXECUTE lines on stdout.

usage: python3 -I workload.py <vocab.txt> <variant>
vocab.txt is `rank<TAB>word` per line (run.sh dumps it from the fixture).
variant `before` issues count + page per search, as the shipped code does;
`after` issues the one statement statements-after.sql prepares.

300 searches: 70% articles, 20% products, 10% users. Half the article and
product searches carry a tenant filter (tenant Zipf over 40, as seeded).
One term (60%) or two (40%), each a vocabulary rank drawn log-uniform from
20..5,000, so match sets run from a few rows to a quarter of an index.
Page 1 (80%), page 2 (15%), pages 3-5 (5%), size 20.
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
    # first vocabulary word at or after that rank (some ranks were dropped as duplicates)
    for k in ranks:
        if k >= r:
            return words[k]
    return words[ranks[-1]]


SIZE = 20
for _ in range(300):
    x = rng.random()
    index = "articles" if x < 0.7 else "products" if x < 0.9 else "users"
    tenant = None
    if index != "users" and rng.random() < 0.5:
        tenant = "t%02d" % int(math.exp(rng.random() * math.log(40)))
    text = term() if rng.random() < 0.6 else term() + " " + term()
    y = rng.random()
    page = 1 if y < 0.8 else 2 if y < 0.95 else rng.randint(3, 5)
    offset = (page - 1) * SIZE
    head = f"'{index}', 'english', '{text}'"
    if tenant:
        head += f", '{tenant}'"
    kind = "tenant" if tenant else "plain"
    if variant == "before":
        print(f"EXECUTE count_{kind}({head});")
        print(f"EXECUTE page_{kind}({head}, {SIZE}, {offset});")
    else:
        print(f"EXECUTE page_{kind}({head}, {SIZE}, {offset});")
