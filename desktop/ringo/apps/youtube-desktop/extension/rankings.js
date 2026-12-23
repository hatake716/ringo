(function(){
  const REGION_LABELS = {JP:'日本',US:'米国',GB:'英国',KR:'韓国',TW:'台湾',DE:'ドイツ',FR:'フランス',IN:'インド',BR:'ブラジル',AU:'豪州',CA:'カナダ'};
  const CAT_LABELS = {music:'音楽',gaming:'ゲーム',movies:'映画',all:'公式人気（API）'};
  const MODE_LABELS = {'regional-growth':'地域別再生数の日次増加率順','velocity':'観測期間の再生増加数順','warming':'初回計測中','official':'YouTube の公開急上昇順'};

  let dialog=null, gen=0, settings={region:'JP',category:'music'}, invoker=null;
  let statusEl, listEl, retryBtn;

  function fmt(n){return n==null||typeof n!=='number'||!Number.isFinite(n)?'—':n.toLocaleString('ja-JP');}
  function pct(v){if(v==null||typeof v!=='number'||!Number.isFinite(v))return '—';const s=v>=0?'+':'';return s+v.toFixed(2)+'%';}

  function isSafeUrl(u){try{const p=new URL(u);return p.protocol==='https:'&&(p.hostname==='youtube.com'||p.hostname==='www.youtube.com'||p.hostname==='charts.youtube.com');}catch(e){return false;}}
  function safeThumb(t,id){if(typeof t==='string'){try{const u=new URL(t);if(u.protocol==='https:'&&(u.hostname==='i.ytimg.com'||u.hostname==='img.youtube.com'))return u.href;}catch(e){}}if(id&&typeof id==='string'&&id.length===11&&/^[A-Za-z0-9_-]+$/.test(id))return 'https://i.ytimg.com/vi/'+id+'/mqdefault.jpg';return '';}
  function safeWatch(id){if(typeof id!=='string'||id.length!==11||!/^[A-Za-z0-9_-]+$/.test(id))return null;return 'https://www.youtube.com/watch?v='+id;}

  function ensureDialog(){
    if(dialog&&dialog.isConnected){dialog.focus();return dialog;}
    invoker=document.activeElement;
    dialog=document.createElement('dialog');
    dialog.id='yd-ranking-dialog';
    const h=document.createElement('h2');h.textContent='地域別の急上昇';
    const closeBtn=document.createElement('button');closeBtn.className='yd-button';closeBtn.textContent='閉じる';closeBtn.onclick=()=>dialog.close();
    const settingsBtn=document.createElement('button');settingsBtn.className='yd-button';settingsBtn.textContent='設定';settingsBtn.onclick=()=>{chrome.runtime.sendMessage({type:'yd:open-settings'}).catch(()=>{});};
    const regionSel=document.createElement('select');regionSel.className='yd-region-select';regionSel.setAttribute('aria-label','地域選択');
    for(const r in REGION_LABELS){const o=document.createElement('option');o.value=r;o.textContent=r+' '+REGION_LABELS[r];regionSel.appendChild(o);}
    const catSel=document.createElement('select');catSel.className='yd-cat-select';catSel.setAttribute('aria-label','カテゴリ選択');
    for(const c in CAT_LABELS){const o=document.createElement('option');o.value=c;o.textContent=CAT_LABELS[c];catSel.appendChild(o);}
    const controls=document.createElement('div');controls.className='yd-rank-controls';
    controls.append(regionSel,catSel);
    statusEl=document.createElement('div');statusEl.className='yd-status';
    listEl=document.createElement('div');listEl.className='yd-rank-list';
    retryBtn=document.createElement('button');retryBtn.className='yd-button';retryBtn.textContent='再試行';retryBtn.style.display='none';
    const topbar=document.createElement('div');topbar.className='yd-rank-topbar';topbar.append(closeBtn,settingsBtn);
    dialog.append(topbar,h,controls,statusEl,retryBtn,listEl);
    document.body.appendChild(dialog);

    regionSel.value=settings.region;catSel.value=settings.category;
    regionSel.onchange=()=>{settings.region=regionSel.value;persist();gen++;load();};
    catSel.onchange=()=>{settings.category=catSel.value;persist();gen++;load();};

    dialog.addEventListener('close',()=>{gen++;if(invoker)invoker.focus();dialog.remove();dialog=null;statusEl=null;listEl=null;retryBtn=null;});
    dialog.addEventListener('cancel',e=>{});
    dialog.addEventListener('click',e=>{const r=dialog.getBoundingClientRect();if(e.target===dialog&&(e.clientX<r.left||e.clientX>r.right||e.clientY<r.top||e.clientY>r.bottom))dialog.close();});

    retryBtn.onclick=()=>load();
    load();
    dialog.showModal();
    return dialog;
  }

  function persist(){chrome.runtime.sendMessage({type:'yd:set-settings',values:{region:settings.region,category:settings.category}}).catch(()=>{});}

  function render(resp){
    if(!dialog||!dialog.isConnected)return;
    listEl.replaceChildren();
    statusEl.textContent='';
    retryBtn.style.display='none';

    const modeLabel=MODE_LABELS[resp.mode]||'';
    const header=document.createElement('div');header.className='yd-rank-mode';header.textContent=modeLabel;listEl.appendChild(header);

    if(resp.notice){const n=document.createElement('div');n.className='yd-rank-notice';n.textContent=resp.notice;statusEl.append(n);}

    let periodText='';
    if(resp.periodEnd){const d=new Date(resp.periodEnd);if(Number.isNaN(d.getTime())){periodText=String(resp.periodEnd);}else{periodText=d.toLocaleString('ja-JP');}}
    if(periodText)statusEl.append(document.createTextNode(' 期間: '+periodText));

    if(resp.source&&isSafeUrl(resp.source)){const a=document.createElement('a');a.href=resp.source;a.target='_blank';a.rel='noopener noreferrer';a.textContent='データ提供元';listEl.appendChild(a);}
    else if(typeof resp.source==='string'&&resp.source)statusEl.append(document.createTextNode(' 出典: '+resp.source));

    const items=resp.items||[];
    if(items.length===0){const p=document.createElement('p');p.className='yd-rank-empty';p.textContent='有効なランキングはまだありません';listEl.appendChild(p);return;}

    items.forEach((it,i)=>{
      const card=document.createElement('div');card.className='yd-rank-card';
      const num=document.createElement('span');num.className='yd-rank-number';num.textContent=i+1;
      if(typeof it.rank==='number'&&Number.isFinite(it.rank)&&it.rank!==i+1){const orig=document.createElement('small');orig.className='yd-rank-orig';orig.textContent='(元:'+it.rank+')';num.append(orig);}

      if(!safeWatch(it.videoId))return;
      const thumbImg=document.createElement('img');thumbImg.className='yd-rank-thumb';thumbImg.src=safeThumb(it.thumbnail,it.videoId);thumbImg.alt=it.title||'';
      const meta=document.createElement('div');meta.className='yd-rank-meta';
      const titleEl=document.createElement('a');const wurl=safeWatch(it.videoId);if(wurl){titleEl.href=wurl;titleEl.onclick=(e)=>{dialog.close();};}else{titleEl.textContent=it.title||'';}
      if(wurl)titleEl.textContent=it.title||'';
      meta.appendChild(titleEl);
      const ch=document.createElement('span');ch.className='yd-rank-channel';ch.textContent=it.channel||'';meta.appendChild(ch);

      if(resp.mode==='regional-growth'){
        let viewVal=null;
        if(typeof it.periodViews==='number'&&Number.isFinite(it.periodViews)){viewVal=it.periodViews;}
        else if(typeof it.viewCount==='number'&&Number.isFinite(it.viewCount)){viewVal=it.viewCount;}
        if(viewVal!==null){const pv=document.createElement('div');pv.className='yd-rank-views';pv.textContent='地域内再生数 '+fmt(viewVal);meta.appendChild(pv);}
        if(typeof it.growthPercent==='number'&&Number.isFinite(it.growthPercent)){const gp=document.createElement('div');gp.className='yd-rank-growth';gp.textContent='日次増加率 '+pct(it.growthPercent);meta.appendChild(gp);}
      }else if(resp.mode==='velocity'){
        if(typeof it.viewCount==='number'&&Number.isFinite(it.viewCount)){const vc=document.createElement('div');vc.className='yd-rank-views';vc.textContent='再生数 '+fmt(it.viewCount);meta.appendChild(vc);}
        if(typeof it.growthPerHour==='number'&&Number.isFinite(it.growthPerHour)){const g=document.createElement('div');g.className='yd-rank-growth';g.textContent='増加 '+fmt(it.growthPerHour)+'再生/時（全世界）';meta.appendChild(g);}
      }

      card.append(num,thumbImg,meta);listEl.appendChild(card);
    });
  }

  function load(){
    const g=++gen;const d=dialog;if(!d||!d.isConnected)return;
    statusEl.textContent='読み込み中…';
    listEl.replaceChildren();
    retryBtn.style.display='none';
    chrome.runtime.sendMessage({type:'yd:rankings',region:settings.region,category:settings.category}).then(resp=>{
      if(g!==gen)return;if(!dialog||!dialog.isConnected)return;render(resp);
    }).catch(()=>{if(g===gen&&dialog&&dialog.isConnected){statusEl.textContent='読み込みに失敗しました';retryBtn.style.display='inline-block';}});
  }

  document.addEventListener('yd:open-rankings',async()=>{
    try{
      const response=await chrome.runtime.sendMessage({type:'yd:get-settings'});
      if(response){Object.assign(settings,response);}
    }catch(e){}
    ensureDialog();
  });
})();
