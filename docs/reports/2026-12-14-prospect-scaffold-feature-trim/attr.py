# Prospect apparatus (non-production): attribute text-symbol bytes to crates and autumn_web modules.
# Usage: attr.py <bin1> <bin2>; columns are bin1-bin2, bin1, bin2 (the "A-B" headers mean first minus second).
import subprocess, sys, re, collections
def load(path):
    out = subprocess.run(["nm","-C","--size-sort","-S",path],capture_output=True,text=True).stdout
    by=collections.Counter(); mod=collections.Counter()
    for line in out.splitlines():
        p=line.split(None,3)
        if len(p)<4 or p[2] not in "tTwW": continue
        size=int(p[1],16); name=p[3]
        name=re.sub(r'^(<|_<)+','',name)
        m=re.match(r'([A-Za-z_][A-Za-z0-9_]*)::(?:([A-Za-z_][A-Za-z0-9_]*)::)?',name)
        crate=m.group(1) if m else "?"
        by[crate]+=size
        if crate=="autumn_web" and m.group(2): mod[m.group(2)]+=size
    return by,mod
a,am=load(sys.argv[1]); b,bm=load(sys.argv[2])
print("total text syms", sum(a.values()), sum(b.values()))
print("-- crates, A-B")
for k,v in sorted(((k,a[k]-b[k]) for k in set(a)|set(b)), key=lambda x:-x[1])[:25]: print(f"{v:>10} {a[k]:>10} {b[k]:>10} {k}")
print("-- autumn_web modules, A-B")
for k,v in sorted(((k,am[k]-bm[k]) for k in set(am)|set(bm)), key=lambda x:-x[1])[:30]: print(f"{v:>10} {am[k]:>10} {bm[k]:>10} {k}")
