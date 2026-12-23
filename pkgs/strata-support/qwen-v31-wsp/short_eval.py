"""Short teacher-forced Qwen evaluation with exact target coverage checks.
prepare: tokenize and validate only (no inference). run: requires idle stopped strata.
compare: paired log-probability differences; a positive value favors the candidate.
"""
import argparse,hashlib,json,os,re,select,struct,subprocess,sys,time
from pathlib import Path
import numpy as np
import qtok
HERE=Path(__file__).resolve().parent
GROUPS=['ja','code','tool','think_en']
def sha(p):return hashlib.sha256(Path(p).read_bytes()).hexdigest()
def prepare(corpus):
 tok,tpl=qtok.load(); result=[]
 for c in json.loads(Path(corpus).read_text())['cases']:
  prompt,plain=qtok.render(tpl,c['messages'],c['tools'],True,'low')
  full,fplain=qtok.render(tpl,c['messages']+[c['assistant']],c['tools'],False,'low')
  pids=qtok.encode(tok,prompt,plain);ids=qtok.encode(tok,full,fplain)
  if ids[:len(pids)]!=pids:raise ValueError(c['id']+': prompt is not exact token prefix')
  # The final template newline is not assistant output; retain end-of-turn token.
  imend=tok.encode('<|im_end|>',parse_special=True)[0]
  end=len(ids)-1
  while end>=len(pids) and ids[end]!=imend:end-=1
  if end<len(pids):raise ValueError('no assistant end marker')
  ids=ids[:end+1]
  # Append one sentinel solely to expose logp(end-of-turn) through prompt windows.
  # It is not scored or counted in routing and comes after every target.
  ids+=tok.encode('\n')
  expected={p:c['group'] for p in range(len(pids),end+1)}
  think_end=tok.encode('</think>',parse_special=True)[0]
  for p in expected:
   expected[p]='think_en'
   if ids[p]==think_end:break
  if len(ids)>4096:raise ValueError('case exceeds short-read window limit')
  result.append(dict(id=c['id'],split=c['split'],group=c['group'],ids=ids,prompt_tokens=len(pids),targets=expected))
 return result
DROP1={'--max-context','--short-read','--kv-resident','--conversation-cache-mib','--conversation-cache-slots','--conversation-cache-min-free-mib','--conversation-cache-min-tokens','--prompt-cache','--suffix-draft','--pipeline-windows','--eos-ids','--dump-routing'}
def engine_args(cfg,pack=None):
 a=cfg['args'];out=[];i=0
 while i<len(a):
  x=a[i]
  if x in {'--serve','--vision'}:i+=1;continue
  if x in DROP1:i+=2;continue
  if x=='--pack' and pack:out +=[x,str(pack)];i+=2;continue
  out.append(x);i+=1
 if cfg.get('layer_split') and '--layer-split' not in out:out+=['--layer-split',str(cfg['layer_split'])]
 return [cfg['exe'],'--serve',*out,'--max-context','8192','--kv-resident','8192','--short-read','4096','--suffix-draft','0','--prompt-cache','0','--pipeline-windows','0']
def waitline(p,prefixes,timeout):
 end=time.monotonic()+timeout; lines=[]
 while time.monotonic()<end:
  if not select.select([p.stdout],[],[],min(1,end-time.monotonic()))[0]:
   if p.poll() is not None:raise RuntimeError('engine exited: '+str(p.returncode))
   continue
  line=p.stdout.readline()
  if not line:raise RuntimeError('engine stdout closed')
  line=line.decode(errors='replace').strip();lines.append(line)
  if any(line.startswith(x) for x in prefixes):return line,lines
 raise TimeoutError('engine response timed out')
def readrows(blob):
 rows=[]
 for l in blob.decode().splitlines():
  x=l.split('\t');rows.append(dict(pos=int(x[0]),target=int(x[1]),logp=float(x[2]),top=int(x[3]),top_logp=float(x[4])))
 return rows

def trace_counts(blob,rows,case,traced_layers):
 # All prompts fit --short-read, so all logged rows use one serial window path.
 # Within each layer records follow token order; MTP/generated trailing records are excluded.
 bylayer={i:[] for i in range(48)};off=0
 while off<len(blob):
  if off+8>len(blob):raise ValueError('truncated routing header')
  l,k=struct.unpack_from('<ii',blob,off);off+=8
  if l not in bylayer or k!=10 or off+8*k>len(blob):raise ValueError('bad routing record')
  es=np.frombuffer(blob,dtype='<i4',count=k,offset=off).copy();off+=8*k
  if np.any((es<0)|(es>=512)):raise ValueError('expert outside range')
  bylayer[l].append(es)
 n=len(rows);counts=np.zeros((4,48,512),np.int64)
 active=set(traced_layers)
 if not n or any((not n<=len(r)<=n+32) if l in active else bool(r) for l,r in bylayer.items()):
  raise ValueError('routing/logpos coverage cannot be aligned: '+str({l:len(r) for l,r in bylayer.items()})+' logpos='+str(n))
 for l,records in bylayer.items():
  if l not in active:continue
  for i,row in enumerate(rows):
   # Routing at pos predicts the token at pos+1, matching LOGPOS target.
   g=case['targets'].get(row['pos']+1)
   if g is not None:np.add.at(counts[GROUPS.index(g),l],records[i],1)
 return counts

def run(a):
 if subprocess.run(['systemctl','--user','is-active','--quiet','strata.service']).returncode==0:raise RuntimeError('stop idle strata.service before running')
 out=Path(a.out);out.mkdir(parents=True,exist_ok=False)
 cfg=json.loads(Path(a.config).read_text());cases=prepare(a.corpus)
 # In the current two-stage engine, --dump-routing receives only the final
 # stage's callbacks. Never infer or synthesize the first stage's routing.
 split=int(cfg.get('layer_split') or 0)
 if not 0<=split<48:raise ValueError('unsupported layer split')
 traced_layers=list(range(split,48))
 cases=[c for c in cases if a.split=='all' or c['split']==a.split]
 if a.limit:cases=cases[:a.limit]
 env=dict(os.environ);env.update(cfg.get('env',{}));env.pop('STRATA_WIN11_GPU_SHARING',None)
 if cfg.get('lib_dirs'):env['LD_LIBRARY_PATH']=':'.join(cfg['lib_dirs']+[env.get('LD_LIBRARY_PATH','')])
 lp=out/'logpos.tsv';trace=out/'routing.bin';args=engine_args(cfg,a.pack)
 env['STRATA_LOGPOS']=str(lp);env['STRATA_LOGPOS_TOPK']='0'
 if a.routing:args+=['--dump-routing',str(trace)]
 allowed=set(cfg.get('env',{}))|{'LD_LIBRARY_PATH','HIP_VISIBLE_DEVICES','ROCR_VISIBLE_DEVICES','HSA_OVERRIDE_GFX_VERSION','STRATA_LOGPOS','STRATA_LOGPOS_TOPK'}
 # Never collect arbitrary caller STRATA_* values: they may be API credentials.
 safeenv={k:env[k] for k in allowed if k in env and not re.search(r'KEY|SECRET|TOKEN|PASSWORD|AUTH|CREDENTIAL',k,re.I)}
 (out/'invocation.json').write_text(json.dumps({'args':args,'env':safeenv,'corpus_sha256':sha(a.corpus),'config_sha256':sha(a.config),'traced_layers':traced_layers,'routing_limitation':'Only final GPU stage is traced; untraced routers are not candidates'},indent=2))
 launcher=['systemd-run','--user','--pipe','--collect','--quiet','--same-dir','-p','LimitMEMLOCK=infinity','-p','MemoryMax=44G','-p','MemorySwapMax=0']
 launcher += ['--setenv='+k+'='+v for k,v in safeenv.items()]
 err=open(out/'engine.log','wb');p=subprocess.Popen(launcher+args,stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=err,env=env,cwd=cfg.get('cwd'),bufsize=0)
 reports=[];allcounts=[]
 try:
  waitline(p,['READY'],a.timeout)
  for case in cases:
   t=time.monotonic();l0=lp.stat().st_size if lp.exists() else 0;r0=trace.stat().st_size if trace.exists() else 0
   p.stdin.write(('GEN 1 '+','.join(map(str,case['ids']))+'\n').encode());p.stdin.flush()
   done,lines=waitline(p,['DONE','ERR'],a.timeout)
   if not done.startswith('DONE'):raise RuntimeError(done)
   # DONE is flushed before the routing file (generate.cpp:19295 vs19434).
   # A guaranteed invalid, side-effect-free VRAM request provides a protocol barrier:
   # the next command is handled only after the preceding routing flush completes.
   p.stdin.write(b'VRAM -1\n');p.stdin.flush()
   barrier,_=waitline(p,['ERR'],a.timeout)
   if barrier!='ERR expected: VRAM [reserve_mib]':raise RuntimeError('unexpected barrier: '+barrier)
   rows=readrows(lp.read_bytes()[l0:]);score={}
   for row in rows:
    pos=row['pos']+1
    if pos in case['targets']:
     if row['target']!=case['ids'][pos]:raise ValueError('LOGPOS token mismatch')
     if pos in score:raise ValueError('duplicate LOGPOS target')
     score[pos]=dict(row,group=case['targets'][pos])
   missing=set(case['targets'])-set(score)
   if missing:raise ValueError(case['id']+': missing target positions '+str(sorted(missing)[:20]))
   report=dict(id=case['id'],split=case['split'],group=case['group'],seconds=round(time.monotonic()-t,3),prompt_tokens=case['prompt_tokens'],targets=len(score),coverage=1.0,rows=list(score.values()),engine_events=lines)
   if a.routing:
    try:
     counts=trace_counts(trace.read_bytes()[r0:],rows,case,traced_layers);allcounts.append(counts);report['routing']='aligned'
    except ValueError as e:report['routing_error']=str(e)
   reports.append(report);(out/'results.json').write_text(json.dumps({'groups':GROUPS,'traced_layers':traced_layers,'routing_limitation':'Only final GPU stage is traced; untraced routers are not candidates','cases':reports},indent=2))
   print(case['id'],len(score),'targets',report['seconds'],'seconds',report.get('routing',report.get('routing_error','')),flush=True)
  if allcounts and len(allcounts)==len(reports):np.savez_compressed(out/'routing-counts.npz',counts=np.stack(allcounts),ids=np.array([r['id'] for r in reports]),splits=np.array([r['split'] for r in reports]),groups=np.array(GROUPS),traced_layers=np.array(traced_layers))
 finally:
  if p.poll() is None:
   try:p.stdin.write(b'QUIT\n');p.stdin.flush();p.wait(timeout=90)
   except (BrokenPipeError,subprocess.TimeoutExpired):p.terminate()
  err.close()

def _finite_json(value,where='root'):
 if isinstance(value,float) and not np.isfinite(value):raise ValueError(where+': NaN/Inf is forbidden')
 if isinstance(value,dict):
  for k,v in value.items():_finite_json(v,where+'.'+str(k))
 elif isinstance(value,list):
  for i,v in enumerate(value):_finite_json(v,where+'['+str(i)+']')

def _load_result(path):
 path=Path(path);d=json.loads(path.read_text());_finite_json(d)
 inv=json.loads((path.parent/'invocation.json').read_text());_finite_json(inv)
 for name in ('corpus_sha256','config_sha256'):
  if not re.fullmatch('[0-9a-f]{64}',inv.get(name,'')):raise ValueError('missing/invalid '+name)
 if d.get('groups')!=GROUPS:raise ValueError('unexpected result categories')
 cases={}
 for c in d['cases']:
  cid=c['id']
  if cid in cases:raise ValueError('duplicate case '+cid)
  if c['split'] not in ('calibration','heldout') or c['group'] not in GROUPS[:3]:raise ValueError('invalid case classification')
  if c.get('coverage')!=1.0:raise ValueError('incomplete target coverage for '+cid)
  rows={}
  for r in c['rows']:
   if type(r['pos']) is not int or type(r['target']) is not int:raise ValueError('target position/id must be integer')
   if r['pos'] in rows:raise ValueError('duplicate target position for '+cid)
   if r['group'] not in (c['group'],'think_en'):raise ValueError('unexpected target category for '+cid)
   if not isinstance(r['logp'],(int,float)) or not np.isfinite(r['logp']):raise ValueError('invalid logp')
   rows[r['pos']]=r
  if c['targets']!=len(rows) or not rows:raise ValueError('target count mismatch for '+cid)
  cases[cid]=(c,rows)
 if not cases:raise ValueError('empty result set')
 return d,inv,cases

def _comparison_metadata(inv):
 # Pack replacement is the treatment; trace filename and LOGPOS destination are outputs.
 args=[];i=0;a=inv.get('args',[])
 while i<len(a):
  if a[i] in ('--pack','--dump-routing'):
   if i+1>=len(a):raise ValueError('malformed engine argument')
   i+=2
  else:args.append(a[i]);i+=1
 env={k:v for k,v in inv.get('env',{}).items() if k!='STRATA_LOGPOS'}
 return {'args':args,'env':env,'traced_layers':inv.get('traced_layers')}

def _validate_pair(base,other):
 bd,bi,bc=base;od,oi,oc=other
 for name in ('corpus_sha256','config_sha256'):
  if bi[name]!=oi[name]:raise ValueError(name+' mismatch')
 if _comparison_metadata(bi)!=_comparison_metadata(oi):raise ValueError('engine settings mismatch beyond allowed pack/trace destinations')
 if bd.get('traced_layers')!=od.get('traced_layers'):raise ValueError('result layer mask mismatch')
 if set(bc)!=set(oc):raise ValueError('case set mismatch')
 for cid,(c,rows) in bc.items():
  other_c,other_rows=oc[cid]
  for k in ('split','group','prompt_tokens','targets'):
   if c[k]!=other_c[k]:raise ValueError(cid+': '+k+' mismatch')
  if {(p,r['target'],r['group']) for p,r in rows.items()}!={(p,r['target'],r['group']) for p,r in other_rows.items()}:raise ValueError(cid+': exact target set mismatch')

def comparison_report(baseline,candidate,repeat=None):
 base=_load_result(baseline);candidate_data=_load_result(candidate);_validate_pair(base,candidate_data)
 repeat_data=_load_result(repeat) if repeat else None
 if repeat_data:_validate_pair(base,repeat_data)
 tok,_=qtok.load();specials=set(tok.special_tokens.values());semantic_cache={}
 def content(t):
  if t not in semantic_cache:
   if not 0<=t<len(tok.tokens):raise ValueError('token id outside tokenizer vocabulary')
   raw=tok.token_bytes(t)
   # Byte fragments of Japanese characters are retained. Whitespace-only tokens and
   # tokenizer-defined control/user specials are removed; punctuation remains meaningful.
   semantic_cache[t]=t not in specials and bool(raw) and not raw.decode('utf-8',errors='replace').isspace()
  return semantic_cache[t]
 def calculate(other,semantic):
  result=[]
  for cid,(c,rows) in base[2].items():
   other_rows=other[2][cid][1]
   for g in GROUPS:
    pairs=[(r,other_rows[p]) for p,r in rows.items() if r['group']==g and (not semantic or content(r['target']))]
    if not pairs:continue
    d=[s['logp']-r['logp'] for r,s in pairs]
    result.append(dict(id=cid,split=c['split'],group=g,tokens=len(d),mean_delta=float(np.mean(d)),baseline_nll=float(np.mean([-r['logp'] for r,s in pairs])),candidate_nll=float(np.mean([-s['logp'] for r,s in pairs]))))
  return result
 report={'positive_delta':'candidate raises reference continuation log probability; not an accuracy score','content_filter':'Exclude tokenizer-defined special tokens and whitespace-only tokens; retain punctuation and UTF-8 fragments. This is not a proof of semantic correctness.','corpus_sha256':base[1]['corpus_sha256'],'config_sha256':base[1]['config_sha256'],'overall':calculate(candidate_data,False),'content_tokens':calculate(candidate_data,True),'summary':[]}
 for metric in ('overall','content_tokens'):
  rr=calculate(repeat_data,metric=='content_tokens') if repeat_data else None
  if rr is not None:report[metric+'_baseline_repeat']=rr
  for split in ('calibration','heldout'):
   for g in GROUPS:
    cases=[r for r in report[metric] if r['split']==split and r['group']==g]
    if not cases:continue
    ds=[r['mean_delta'] for r in cases]
    item=dict(metric=metric,split=split,group=g,cases=len(cases),tokens=sum(r['tokens'] for r in cases),mean_delta=float(np.mean(ds)),min_case_delta=float(min(ds)),max_case_delta=float(max(ds)),per_case={r['id']:r['mean_delta'] for r in cases})
    if rr is not None:
     noise=[abs(r['mean_delta']) for r in rr if r['split']==split and r['group']==g]
     item['repeat_mean_absolute_case_delta']=float(np.mean(noise));item['repeat_max_absolute_case_delta']=float(max(noise))
     item['mean_exceeds_repeat_mean_absolute_variation']=item['mean_delta']>item['repeat_mean_absolute_case_delta']
     item['note']='One repeat estimates run variation only; this is not a statistical significance test.'
    report['summary'].append(item)
 return report

def compare(a):
 print(json.dumps(comparison_report(a.baseline,a.candidate,a.repeat),indent=2,allow_nan=False))

if __name__=='__main__':
 ap=argparse.ArgumentParser(description=__doc__);sub=ap.add_subparsers(dest='cmd',required=True)
 pp=sub.add_parser('prepare');pp.add_argument('--corpus',default=str(HERE/'short-corpus.json'))
 rp=sub.add_parser('run');rp.add_argument('config');rp.add_argument('out');rp.add_argument('--pack');rp.add_argument('--corpus',default=str(HERE/'short-corpus.json'));rp.add_argument('--split',choices=['all','calibration','heldout'],default='all');rp.add_argument('--limit',type=int,default=0);rp.add_argument('--routing',action='store_true');rp.add_argument('--timeout',type=int,default=900)
 cp=sub.add_parser('compare');cp.add_argument('baseline');cp.add_argument('candidate');cp.add_argument('--repeat',help='Independent unmodified baseline results for run-variation comparison')
 a=ap.parse_args()
 if a.cmd=='prepare':
  d=prepare(a.corpus);print(json.dumps([dict(id=c['id'],split=c['split'],total=len(c['ids']),targets=len(c['targets']),groups={g:sum(x==g for x in c['targets'].values()) for g in GROUPS}) for c in d],indent=2))
 elif a.cmd=='run':run(a)
 else:compare(a)
