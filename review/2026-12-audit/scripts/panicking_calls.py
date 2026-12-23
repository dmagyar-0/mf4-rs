import re,glob,collections
tot=collections.Counter();per=collections.Counter()
for f in sorted(glob.glob('src/**/*.rs',recursive=True)):
    if 'test' in f.split('/')[-1]: print('skip',f); continue
    L=open(f).read().split('\n');i=0
    while i<len(L):
        if L[i].strip().startswith(('#[cfg(test)]','#[cfg(all(test')):
            j=i+1
            d=0;seen=False
            while j<len(L):
                d+=L[j].count('{')-L[j].count('}')
                if '{' in L[j]: seen=True
                if (seen and d<=0) or (not seen and L[j].rstrip().endswith(';')): break
                j+=1
            i=j+1;continue
        s=L[i].strip()
        if not s.startswith('//'):
            for k,p in dict(unwrap=r'\.unwrap\(\)',expect=r'\.expect\(',panic=r'\bpanic!',unreachable=r'unreachable!',todo=r'todo!|unimplemented!',assert_=r'(?<!debug_)\bassert(_eq|_ne)?!').items():
                n=len(re.findall(p,s))
                if n: tot[k]+=n;per[f]+=n;print(f'{f}:{i+1}: {s[:150]}')
        i+=1
print(tot,per)
