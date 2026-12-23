"""Inspect router BF16 matrices; create a reversible experimental COPY, never edit an installed pack.
Candidates are hypotheses, not claimed improvements. Selection uses calibration routing only.
"""
import argparse,hashlib,json,os,shutil,subprocess
from pathlib import Path
import numpy as np

def sha(path):
 h=hashlib.sha256()
 with open(path,'rb') as f:
  for b in iter(lambda:f.read(8<<20),b''):h.update(b)
 return h.hexdigest()
def rows(pack):
 out=[]
 for line in (pack/'index.txt').read_text().splitlines():
  x=line.split()
  if x and x[0].endswith('.ffn_gate_inp.weight'):
   if len(x)<9:raise ValueError('short index row')
   file,kind,off,nbytes=map(int,x[1:5]);width,height=map(int,x[7:9])
   if file!=0 or kind!=4 or nbytes!=2*width*height:raise ValueError('router is not contiguous BF16 in dense.bin')
   layer=int(x[0].split('.')[1]);out.append(dict(name=x[0],layer=layer,offset=off,nbytes=nbytes,width=width,height=height))
 if len(out)!=48 or {r['layer'] for r in out}!=set(range(48)):raise ValueError('expected 48 Qwen router matrices')
 return sorted(out,key=lambda r:r['layer'])
def f32(bits):return (bits.astype(np.uint32)<<16).view(np.float32)
def bf16(x):
 u=np.asarray(x,dtype=np.float32).view(np.uint32)
 return ((u+np.uint32(0x7fff)+((u>>16)&1))>>16).astype('<u2')
def read(pack,r):
 with open(pack/'dense.bin','rb') as f:f.seek(r['offset']);b=f.read(r['nbytes'])
 return np.frombuffer(b,dtype='<u2').copy().reshape(r['height'],r['width'])
def inspect(a):
 pack=Path(a.pack);summary=[]
 for r in rows(pack):
  w=f32(read(pack,r));norm=np.linalg.norm(w,axis=1);mean=w.mean(axis=1)
  summary.append(dict(layer=r['layer'],shape=list(w.shape),finite=bool(np.isfinite(w).all()),zero_rows=int((norm==0).sum()),norm_quantiles=np.quantile(norm,[0,.01,.25,.5,.75,.99,1]).tolist(),row_mean_quantiles=np.quantile(mean,[0,.5,1]).tolist()))
 print(json.dumps(summary,indent=2))
def candidate(a):
 pack=Path(a.pack).resolve();out=Path(a.out).resolve()
 if out==pack or out.exists():raise ValueError('candidate destination must be new and distinct')
 if not 0<abs(a.scale-1)<=.02+1e-10:raise ValueError('candidate scale must differ from 1 by at most 2%')
 if not 1<=a.experts<=8:raise ValueError('1 to 8 selected experts per layer only')
 z=np.load(a.counts);counts=z['counts'];ids=z['ids'];splits=z['splits'];groups=z['groups'].tolist()
 traced=np.asarray(z['traced_layers'],dtype=int)
 if len(traced)==0 or np.any((traced<0)|(traced>=48)):raise ValueError('invalid traced layers')
 if groups!=['ja','code','tool','think_en'] or counts.shape[1:]!=(4,48,512):raise ValueError('unexpected routing counts format')
 keep=np.flatnonzero(splits=='calibration')
 if len(keep)<6:raise ValueError('need all six calibration cases')
 # Per-token selection frequency; each token selects 10 experts per layer.
 rates=[]
 for g in range(4):
  per=[]
  for i in keep:
   x=counts[i,g].astype(np.float64);tokens=x.sum(axis=1)/10
   if np.any(tokens):
    nt=tokens[traced]
    if not np.all(nt==nt[0]) or nt[0]<=0 or np.any(np.delete(tokens,traced)!=0):raise ValueError('incomplete or unexpected traced layer coverage')
    per.append(x/nt[0])
  if not per:raise ValueError('missing calibration category')
  rates.append(np.mean(per,axis=0))
 domain=np.mean(rates[:3],axis=0);background=rates[3]
 # Select experts that are used more in the target outputs than in English reasoning,
 # with measured support in at least two domain categories; avoid rare unstable ratios.
 score=domain-background
 support=sum((r>=.02).astype(int) for r in rates[:3])
 eligible=(domain>=.04)&(support>=2)&(score>0)
 selected={}
 for l in traced.tolist():
  choices=np.flatnonzero(eligible[l]);choices=choices[np.argsort(-score[l,choices],kind='stable')][:a.experts]
  if len(choices):selected[l]=choices.tolist()
 if not selected:raise ValueError('no supported domain-selective router rows')
 rr=rows(pack);basehash=sha(pack/'dense.bin');out.mkdir(parents=True)
 try:
  for p in pack.iterdir():
   if p.name=='dense.bin':subprocess.run(['cp','--reflink=auto','--',str(p),str(out/p.name)],check=True)
   else:(out/p.name).symlink_to(p,target_is_directory=p.is_dir())
  if os.stat(pack/'dense.bin').st_ino==os.stat(out/'dense.bin').st_ino:raise ValueError('copy shares source inode')
  manifest={'experimental':True,'accepted':False,'method':'Selective BF16 router row scaling from calibration-only task-conditioned routing frequencies; not article Qwen0.8B patch','source_pack':str(pack),'source_dense_sha256':basehash,'counts_sha256':sha(a.counts),'scale':a.scale,'max_experts_per_layer':a.experts,'traced_layers':traced.tolist(),'routing_limitation':'Only final GPU stage is traced; untraced routers are untouched','selection':'mean(equal-weight ja,code,tool per-case per-token routing rate) minus English reasoning rate; domain>=0.04; >=2 domains have rate>=0.02; positive difference; stable descending sort','changed':[]}
  originals={}
  with open(out/'dense.bin','r+b') as f:
   for r in rr:
    l=r['layer'];es=selected.get(l,[])
    if not es:continue
    b=read(pack,r);w=f32(b)
    for e in es:
     orig=b[e].copy();after=bf16(w[e]*a.scale)
     if not np.isfinite(f32(after)).all():raise ValueError('nonfinite candidate')
     key=f'layer{l}_expert{e}';originals[key]=orig
     off=r['offset']+2*r['width']*e
     f.seek(off);f.write(after.tobytes())
     manifest['changed'].append(dict(layer=l,expert=e,offset=off,width=r['width'],domain_rate=float(domain[l,e]),reasoning_rate=float(background[l,e]),difference=float(score[l,e]),changed_values=int(np.sum(orig!=after)),before_sha256=hashlib.sha256(orig.tobytes()).hexdigest(),after_sha256=hashlib.sha256(after.tobytes()).hexdigest()))
   f.flush();os.fsync(f.fileno())
  if sha(pack/'dense.bin')!=basehash:raise ValueError('source pack changed concurrently')
  manifest['candidate_dense_sha256']=sha(out/'dense.bin');manifest['changed_values']=sum(x['changed_values'] for x in manifest['changed'])
  np.savez_compressed(out/'router-original-rows.npz',**originals)
  (out/'router-candidate.json').write_text(json.dumps(manifest,indent=2))
  print(json.dumps({'candidate':str(out),'rows':len(manifest['changed']),'changed_values':manifest['changed_values'],'sha256':manifest['candidate_dense_sha256'],'accepted':False},indent=2))
 except BaseException:
  # Leave evidence in a clearly failed candidate; never modify source or silently deploy.
  (out/'FAILED').write_text('Candidate creation did not complete. Do not use this directory.\n');raise
if __name__=='__main__':
 p=argparse.ArgumentParser(description=__doc__);s=p.add_subparsers(dest='cmd',required=True)
 i=s.add_parser('inspect');i.add_argument('pack')
 c=s.add_parser('candidate');c.add_argument('pack');c.add_argument('counts');c.add_argument('out');c.add_argument('--scale',type=float,default=1.01);c.add_argument('--experts',type=int,default=4)
 a=p.parse_args();inspect(a) if a.cmd=='inspect' else candidate(a)
