import sys,os,subprocess,time,re
S='/tmp/claude-0/s/021460768300/scratchpad';sys.path.insert(0,S)
from mutants import M
root,k,n=sys.argv[1],int(sys.argv[2]),int(sys.argv[3])
env=dict(os.environ,TMPDIR=root+'/tmpd',RUST_MIN_STACK='4194304',CARGO_TARGET_DIR=root+'/target'); os.makedirs(root+'/tmpd',exist_ok=True)
FULL=os.environ.get('FULL')
SK='' if FULL else ' '.join('--skip '+x for x in ['without_limit','array_channels_have_a_limit','large_stored_arrays','large_reads_give','output_may_be_the_input','of_any_size'])
only=sys.argv[4:]
for i,(id,f,a,b) in enumerate(M):
    if only and id[:2] not in only: continue
    if i%n!=k: continue
    p=root+'/'+f; s=open(p).read()
    if s.count(a)!=1: r=f'NOTAPPLIED count={s.count(a)}'
    else:
        t=time.time(); open(p,'w').write(s.replace(a,b))
        try:
            try:
                o=subprocess.run(['bash','-c','ulimit -v 6000000; exec timeout -k 5 240 cargo test -j2 --features http --lib --tests -- --test-threads=3 '+SK],cwd=root,env=env,capture_output=True,text=True); out=o.stdout+o.stderr; rc=o.returncode
            finally: open(p,'w').write(s)
            fails=re.findall(r'^test (\S+) \.\.\. FAILED',out,re.M)
            r=('SURVIVED' if rc==0 else 'BUILDFAIL '+' '.join(re.findall(r'^error.*',out,re.M)[:2]) if 'could not compile' in out else 'TIMEOUT' if rc==124 else f'killed {len(fails)} {fails[:3]}')+f' {time.time()-t:.0f}s'
        except Exception as e: r='EXC '+repr(e)
    print(id,r,flush=True)
print('DONE',flush=True)
