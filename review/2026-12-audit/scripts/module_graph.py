import re,glob,collections
def strip(s):
    # blank comments, strings; keep newlines
    pat=re.compile(r'//[^\n]*|/\*.*?\*/|r#".*?"#|b?"(?:\\.|[^"\\])*"|\'(?:\\.[^\']*|[^\'\\])\'',re.S)
    return pat.sub(lambda m:'\n'*m.group().count('\n')+'""' if m.group()[0] in 'rb"' else '\n'*m.group().count('\n'),s)
E=collections.defaultdict(lambda:collections.defaultdict(list)); F=[]
files=sorted(glob.glob('src/**/*.rs',recursive=True))
def mod(f): return f[4:-3].replace('/mod','')
mods={mod(f) for f in files}
for f in files:
    s=strip(open(f).read()); m=mod(f)
    ti=re.search(r'#\[cfg\(test\)\]\s*mod \w+\s*\{',s); tl=s[:ti.start()].count('\n') if ti else None
    if tl: print('TESTMOD',f,tl+1,s.count('\n'))
    for x in re.finditer(r'crate::',s):
        ln=s[:x.start()].count('\n')+1
        if tl and ln>tl: continue
        r=s[x.end():x.end()+600]
        items=[]
        if r[0]=='{':
            d=0
            for i,c in enumerate(r):
                d+=c=='{'; d-=c=='}'
                if d==0: break
            body=r[1:i]; items=[re.sub(r'\s','',p) for p in re.split(r',(?![^{]*\})',body)]
        else: items=[re.match(r'[\w:]+',r).group()]
        for it in items:
            p=[q for q in it.split('::') if q]; t=None
            for k in range(len(p),0,-1):
                if '/'.join(p[:k]) in mods: t='/'.join(p[:k]);break
            E[m][t or 'ROOT:'+(p[0] if p else '?')].append(ln)
    for x in re.finditer(r'\bfn (\w+)',s):
        # args
        i=x.end();
        while s[i]!='(':i+=1
        d=0;j=i;ang=0;n=0;last=''
        while True:
            c=s[j]
            if c in '([{':d+=1
            elif c in ')]}':
                d-=1
                if d==0:break
            elif d==1:
                if c=='<':ang+=1
                elif c=='>' and s[j-1]!='-':ang-=1
                elif c==',' and ang==0:n+=1;last=''
                elif not c.isspace():last+=c
            if d>1:last+='x'
            j+=1
        n+=bool(last)
        k=j;d=0
        while s[k] not in '{;':
            k+=1
        if s[k]==';':continue
        e=k
        while True:
            if s[e]=='{':d+=1
            elif s[e]=='}':
                d-=1
                if d==0:break
            e+=1
        a=s[:x.start()].count('\n')+1;b=s[:e].count('\n')+1
        F.append((b-a+1,n,f,a,x[1], bool(tl and a>tl)))
for m in sorted(E): print(m,'->',{t:l[:4] for t,l in sorted(E[m].items())})
print('LONG');[print(x) for x in sorted(F,reverse=True)[:25]]
print('ARGS');[print(x[1],x) for x in sorted(F,key=lambda x:-x[1])[:18]]
print('over100',sum(x[0]>100 and not x[5] for x in F),'over60',sum(x[0]>60 and not x[5] for x in F),'n',len(F), 'args>7',sum(x[1]>7 for x in F))
g={m:{t for t in E[m] if t in mods and t!=m} for m in mods}
idx={};low={};st=[];c=[0]
def sc(v):
    idx[v]=low[v]=c[0];c[0]+=1;st.append(v)
    for w in g[v]:
        if w not in idx: sc(w);low[v]=min(low[v],low[w])
        elif w in st: low[v]=min(low[v],idx[w])
    if low[v]==idx[v]:
        r=[]
        while True:
            w=st.pop();r.append(w)
            if w==v:break
        if len(r)>1:print('SCC',r)
for v in mods:
    if v not in idx:sc(v)
print('MUTUAL',[(a,b) for a in mods for b in g[a] if a<b and a in g[b]])
print('FANIN',collections.Counter(t for m in g for t in g[m]).most_common(12))
print('=======SIM')
def scc(g):
    idx={};low={};st=[];c=[0];out=[]
    def sc(v):
        idx[v]=low[v]=c[0];c[0]+=1;st.append(v)
        for w in g.get(v,()):
            if w not in idx: sc(w);low[v]=min(low[v],low[w])
            elif w in st: low[v]=min(low[v],idx[w])
        if low[v]==idx[v]:
            r=[]
            while True:
                w=st.pop();r.append(w)
                if w==v:break
            if len(r)>1:out.append(sorted(r))
    for v in list(g):
        if v not in idx:sc(v)
    return out
def top(m): return 'blocks/conversion' if m.startswith('blocks/conversion') else m.split('/')[0]
def tg(g,f):
    o={}
    for m in g:
        for t in g[m]:
            a,b=f(m),f(t)
            o.setdefault(a,set())
            if a!=b:o[a].add(b)
    return o
print('top',{k:sorted(v) for k,v in tg(g,lambda m:m.split('/')[0]).items()})
print('topSCC',scc(tg(g,lambda m:m.split('/')[0])))
g2={m:set(v) for m,v in g.items()}
for m in ['blocks/common','blocks/conversion/base','blocks/conversion/formula','attachment','parsing/reader_walk','parsing/source_info','fragments']: g2[m].discard('index')
print('after moving ByteRangeReader:',scc(tg(g2,lambda m:m.split('/')[0])))
