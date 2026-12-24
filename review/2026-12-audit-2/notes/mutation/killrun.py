import subprocess,re
from mutants import M
root='mut'
def run():
    o=subprocess.run('ulimit -v 6000000; timeout 200 cargo test -j3 --no-fail-fast --features http --test killers --test list_data --test isr -- k',shell=True,cwd=root,capture_output=True,text=True); t=o.stdout+o.stderr
    return re.findall(r'^test (\S*k\d+\w*) \.\.\. FAILED',t,re.M), re.findall(r"^error.*|panicked at.*\n.*",t,re.M)[:4]
print('orig',run(),flush=True)
for id,f,a,b in M:
    if id[:2] in '09 14 15 16 17 19 24 25 26 29 30 31 35 37 42'.split():
        p=root+'/'+f; s=open(p).read(); open(p,'w').write(s.replace(a,b))
        try: print(id,run()[0],flush=True)
        finally: open(p,'w').write(s)
