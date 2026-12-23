import re,os,glob,collections
R='./'
def rd(p): return open(p,errors='replace').read()
src=[p for p in glob.glob(R+'src/**/*.rs',recursive=True)]
W=lambda s:collections.Counter(re.findall(r'\w+',s))
def strip(s): return re.sub(r'//.*','',s)
S={}
T=collections.Counter()
for p in src:
    s=rd(p); 
    i=s.find('#[cfg(test)]')
    if i>=0 and 'mod' in s[i:i+40]: T+=W(strip(s[i:])); s=s[:i]
    if 'test' in os.path.basename(p): T+=W(strip(s)); s=''
    S[p]=strip(s)
sw=collections.Counter()
for s in S.values(): sw+=W(s)
tests=T+sum((W(strip(rd(p))) for p in glob.glob(R+'tests/*.rs')),collections.Counter())
ex=sum((W(strip(rd(p))) for p in glob.glob(R+'examples/**/*.rs',recursive=True)+glob.glob(R+'benches/*.rs')),collections.Counter())
doc=sum((W(rd(p)) for p in [R+'README.md',R+'docs/API.md',R+'docs/api-contract.json']),collections.Counter())
for p,s in sorted(S.items()):
    if p.endswith(('python.rs','wasm.rs')): continue
    for m in re.finditer(r'\bpub(?:\(crate\))? (?:async |const |unsafe )*(?:fn|struct|enum|trait|const|type|static) (\w+)',s):
        n=m.group(1); d=sum(len(re.findall(r'\b(?:fn|struct|enum|trait|const|type) '+n+r'\b',x)) for x in S.values())
        if sw[n]-d<=0: print(f"{p[len(R):]}:{s[:m.start()].count(chr(10))+1} {n} defs={d} test={tests[n]} ex={ex[n]} doc={doc[n]}")
