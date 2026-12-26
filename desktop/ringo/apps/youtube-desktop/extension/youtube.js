(function(){
const settings={region:'JP',category:'music',autoAudio:true,autoSummary:true};
let generation = 0;
let lastUrlId = null;
let metadata = null;
let settingsReady = false;
let navigating = false;
let view = null;
let settingsRevision = 0;
const AUTO_DELAY_MS = 350;
const RETRY_DELAY_MS = 1500;

const ICONS = {
  sparkle: [
    'M12 3l1.8 5.2L19 10l-5.2 1.8L12 17l-1.8-5.2L5 10l5.2-1.8z',
    'M19 3l.6 1.8L21.4 5.4l-1.8.6L19 7.8l-.6-1.8-1.8-.6 1.8-.6z'
  ],
  trending: [
    'M3 17l6-6 4 4 8-8',
    'M15 7h6v6'
  ],
  connect: [
    'M10 14a3.5 3.5 0 0 0 5 0l3.5-3.5a3.5 3.5 0 0 0-5-5L12 7',
    'M14 10a3.5 3.5 0 0 0-5 0l-3.5 3.5a3.5 3.5 0 0 0 5 5L12 17'
  ],
  retry: [
    'M21 12a9 9 0 1 1-2.64-6.36',
    'M21 3v6h-6'
  ],
  settings: [
    'M4 7h9',
    'M17 7h3',
    'M4 17h3',
    'M11 17h9'
  ]
};

function makeSvgIcon(paths, size = 16, className = 'yd-icon', circles = []) {
  const ns = 'http://www.w3.org/2000/svg';
  const svg = document.createElementNS(ns, 'svg');
  svg.setAttribute('viewBox', '0 0 24 24');
  svg.setAttribute('width', String(size));
  svg.setAttribute('height', String(size));
  svg.setAttribute('fill', 'none');
  svg.setAttribute('stroke', 'currentColor');
  svg.setAttribute('stroke-width', '1.85');
  svg.setAttribute('stroke-linecap', 'round');
  svg.setAttribute('stroke-linejoin', 'round');
  svg.setAttribute('aria-hidden', 'true');
  if (className) svg.setAttribute('class', className);
  for (const d of paths) {
    const p = document.createElementNS(ns, 'path');
    p.setAttribute('d', d);
    svg.appendChild(p);
  }
  for (const [cx, cy, r] of circles) {
    const c = document.createElementNS(ns, 'circle');
    c.setAttribute('cx', String(cx));
    c.setAttribute('cy', String(cy));
    c.setAttribute('r', String(r));
    svg.appendChild(c);
  }
  return svg;
}

function makeButtonContent(button, iconKey, labelText, size = 15, iconClass = 'yd-icon', labelClass = 'yd-btn-label') {
  const circles = iconKey === 'settings' ? [[15, 7, 2], [9, 17, 2]] : [];
  button.appendChild(makeSvgIcon(ICONS[iconKey], size, iconClass, circles));
  const span = document.createElement('span');
  span.className = labelClass;
  span.textContent = labelText;
  button.appendChild(span);
}

function sendMsg(type,payload){return chrome.runtime.sendMessage(Object.assign({type},payload||{}));}

async function runButtonAction(button, type, openingText) {
  const scope = button.closest('#yd-summary, #yd-guide-tools, #yd-mini-tools');
  let status = scope?.querySelector('.yd-status');
  if (!status) {
    status = document.createElement('div');
    status.className = 'yd-status';
    status.setAttribute('role', 'status');
    if (scope) {
      scope.appendChild(status);
    } else {
      button.parentElement.appendChild(status);
    }
  }

  status.textContent = openingText;
  button.disabled = true;

  try {
    const res = await sendMsg(type);
    if (!res || res.ok !== true) {
      if (status.isConnected) {
        status.textContent = res?.message || res?.error || '操作を完了できませんでした。再試行してください。';
      }
    } else {
      if (status.isConnected) {
        status.textContent = type === 'yd:connect' ? 'Gemini を開きました' : '設定を開きました';
      }
    }
  } catch (e) {
    if (status.isConnected) {
      status.textContent = e?.message || '操作に失敗しました。再試行してください。';
    }
  } finally {
    if (button.isConnected) {
      button.disabled = false;
    }
  }
}

function currentVideoId(){
  const u=new URL(location.href);
  if(u.pathname!=='/watch')return null;
  const v=u.searchParams.get('v');
  return v&&/^[a-zA-Z0-9_-]{11}$/.test(v)?v:null;
}

function currentTitle(){const t=document.querySelector('ytd-video-primary-info-renderer #title');return t?t.textContent.trim():'';}

function ensurePanel(){
  const vid=currentVideoId();
  if(!vid)return null;
  const secondary=document.querySelector('#secondary-inner')||document.querySelector('ytd-watch-flexy #secondary');
  if(!secondary)return null;
  let panel=document.getElementById('yd-summary');
  if(panel&&panel.dataset.vid!==vid){panel.remove();panel=null;}
  if(!panel){
    panel=document.createElement('div');
    panel.id='yd-summary';
    panel.className='yd-panel';
    panel.dataset.vid=vid;
    const headerRow=document.createElement('div');headerRow.className='yd-panel-header';
    const titleGroup=document.createElement('div');titleGroup.className='yd-title-group';
    const header=document.createElement('h2');header.textContent='Gemini の動画要約';
    titleGroup.append(makeSvgIcon(ICONS.sparkle,18,'yd-title-icon'),header);
    const status=document.createElement('div');status.className='yd-status';status.textContent='読み込み中...';
    headerRow.append(titleGroup,status);
    const body=document.createElement('div');body.className='yd-summary-body yd-body';
    body.addEventListener('click',e=>{const chip=e.target.closest&&e.target.closest('.yd-ts');if(chip&&body.contains(chip)){YDSummaryFormat.seek(document,Number(chip.getAttribute('data-seconds')));if(e.detail)chip.blur();}});
    const audio=document.createElement('div');audio.className='yd-audio';
    const actions=document.createElement('div');actions.className='yd-actions';
    const b1=document.createElement('button');b1.type='button';b1.className='yd-button yd-connect';
    makeButtonContent(b1,'connect','Gemini に接続',15);
    b1.addEventListener('click',()=>runButtonAction(b1,'yd:connect','Gemini を開いています…'));
    const b2=document.createElement('button');b2.type='button';b2.className='yd-button yd-retry';
    makeButtonContent(b2,'retry','再試行',15);
    b2.addEventListener('click',()=>requestSummary(currentVideoId(),currentTitle(),true));
    const b3=document.createElement('button');b3.type='button';b3.className='yd-button';
    makeButtonContent(b3,'settings','設定',15);
    b3.addEventListener('click',()=>runButtonAction(b3,'yd:open-settings','設定を開いています…'));
    actions.appendChild(b1);actions.appendChild(b2);actions.appendChild(b3);
    const footer=document.createElement('div');footer.className='yd-footer';footer.textContent='AI要約には誤りが含まれる場合があります';
    panel.appendChild(headerRow);panel.appendChild(body);panel.appendChild(audio);panel.appendChild(actions);panel.appendChild(footer);
    secondary.insertBefore(panel,secondary.firstChild);

  }
  return panel;
}

function setPanelState(active){
  const flex=document.querySelector('ytd-watch-flexy');
  if(flex)flex.classList.toggle('yd-summary-active',active);
}

function renderSummary(panel,text,url){
  const status=panel.querySelector('.yd-status');
  const body=panel.querySelector('.yd-body');
  const footer=panel.querySelector('.yd-footer');
  YDSummaryFormat.render(body, text);
  const oldLink=footer.querySelector('a[id="yd-gemini-link"]')||footer.querySelector('a.yd-gemini-link');
  if(oldLink)oldLink.remove();
  if(url&&url.startsWith('https://gemini.google.com/')){
    const a=document.createElement('a');a.href=url;a.target='_blank';a.rel='noopener';a.textContent='Gemini で開く';a.id='yd-gemini-link';
    footer.appendChild(a);
  }
  status.textContent='完了';
}

function renderError(panel,msg){
  panel.querySelector('.yd-status').textContent=msg;
  panel.querySelector('.yd-body').textContent='';
}

function makeView(videoId) {
  return {videoId,generation,status:'idle',timer:null,pending:null,retries:0,held:null,message:'',revision:0};
}

function cancelScheduled(target=view) {
  if (target && target.timer !== null) { clearTimeout(target.timer); target.timer = null; }
}

function isCurrent(target,token) {
  return target && view===target && generation===token && target.generation===token
    && currentVideoId()===target.videoId && !navigating && settingsReady
    && settings.autoSummary===true && !!metadata && metadata.videoId===target.videoId && metadata.live===false;
}

function paintView(panel) {
  const target=view;
  if (!target || !panel || !panel.isConnected || panel.dataset.vid!==target.videoId) return;
  const retry=panel.querySelector('.yd-retry');
  if (retry) {
    retry.disabled=(target.status==='running');
    const lbl=retry.querySelector('.yd-btn-label');
    (lbl||retry).textContent=target.status==='running'?'要約中…':'再試行';
  }
  const connectBtn=panel.querySelector('.yd-connect');
  if (connectBtn) {
    connectBtn.classList.toggle('yd-button-primary', target.status==='error' && target.held && target.held.status==='login');
  }
  if (panel.__ydView===target && panel.__ydRevision===target.revision) return;
  panel.__ydView=target; panel.__ydRevision=target.revision;
  const body=panel.querySelector('.yd-body');
  const statusEl=panel.querySelector('.yd-status');
  const old=panel.querySelector('#yd-gemini-link');
  if(!body||!statusEl)return;
  statusEl.dataset.state=target.status;
  if (target.status==='done' && target.held && target.held.status==='ok') {
    renderSummary(panel,target.held.text,target.held.url);
  } else if (target.status==='error') {
    renderError(panel,target.message||(target.held && target.held.message)||'要約の生成に失敗しました');
    if (old) old.remove();
  } else if (target.status==='running') {
    statusEl.textContent='要約を生成しています…';
    body.textContent='';
    if (old) old.remove();
  } else if (target.status==='scheduled') {
    statusEl.textContent=(target.held&&target.held.status==='error')
      ?target.message+' 自動で再試行します…':'要約を準備しています…';
    body.textContent='';
    if (old) old.remove();
  } else {
    statusEl.textContent='動画情報を確認しています…';
    body.textContent='';
    if (old) old.remove();
  }
}

function paintCurrent() {
  const panel=document.querySelector('#yd-summary');
  if (panel) paintView(panel);
}

function scheduleSummary(target,delay) {
  const token=generation;
  if (!isCurrent(target,token)) return;
  cancelScheduled(target);
  target.status='scheduled'; target.revision++;
  paintCurrent();
  target.timer=setTimeout(()=>{
    target.timer=null;
    if (!isCurrent(target,token)) {
      if (view===target && generation===token) {
        target.status=target.held&&target.held.status==='error'?'error':'idle';
        target.revision++; paintCurrent();
      }
      return;
    }
    requestSummary(target.videoId,currentTitle(),false);
  },delay);
}

function requestSummary(vid,title,force){
  const target=view;
  const token=generation;
  if(vid!==currentVideoId()) return Promise.resolve();
  const own=document.getElementById('yd-summary');
  if(!isCurrent(target,token)||vid!==target.videoId){
    if(force===true&&own&&own.isConnected){
      const el=own.querySelector('.yd-status');
      if(el) el.textContent='動画情報または設定を確認中です。数秒待ってから再試行してください。';
    }
    return Promise.resolve();
  }
  if(target.status==='running') return target.pending;
  cancelScheduled(target);
  if(force===true) target.retries=0;
  const useTitle=(typeof metadata.title==='string'&&metadata.title.length>0)?metadata.title:currentTitle();
  target.status='running';
  target.held=null;
  target.message='';
  target.revision++;
  paintCurrent();
  const job=(async()=>{
    await Promise.resolve();
    if(!isCurrent(target,token))return;
    try{
      const response=await sendMsg('yd:summary',{videoId:vid,title:useTitle,force:force===true});
      if(!isCurrent(target,token)) return;
      target.pending=null;
      target.held=response;
      if(response.status==='ok'){
        target.status='done';
        target.message='';
      }else{
        target.status='error';
        target.message=response.status==='login'?'Gemini に接続してログインを確認してください':(response.message||'エラーが発生しました');
      }
      target.revision++;
    }catch(e){
      if(!isCurrent(target,token)) return;
      target.pending=null;
      const message=String((e&&e.message)||e||'エラーが発生しました');
      target.held={status:'error',message,retryable:false};
      target.status='error';
      target.message=message;
      target.revision++;
    }
    if(target.held&&target.held.status==='error'&&target.held.retryable===true&&target.retries===0&&isCurrent(target,token)){
      target.retries=1;
      scheduleSummary(target,RETRY_DELAY_MS);
    }else{
      paintCurrent();
    }
  })();
  target.pending=job;
  return job;
}

function reconcile() {
  const vid = currentVideoId();
  if (vid !== lastUrlId) {
    cancelScheduled(view);
    generation++;
    lastUrlId = vid;
    view = null;
    const old = document.getElementById('yd-summary');
    if (old) old.remove();
    setPanelState(false);
    metadata = metadata && metadata.videoId === vid ? metadata : null;
  }
  if (!vid || navigating || !settingsReady) return;
  if (!settings.autoSummary) {
    if (view) { cancelScheduled(view); generation++; view = null; }
    removeOwnPanel();
    setPanelState(false);
    return;
  }
  if (!metadata || typeof metadata.live !== 'boolean' || metadata.videoId !== vid) return;
  if (metadata.live) {
    if (view) { cancelScheduled(view); generation++; view = null; }
    removeOwnPanel();
    setPanelState(false);
    return;
  }
  if (!view) view = makeView(vid);
  ensurePanel();
  const panel = document.getElementById('yd-summary');
  if (!panel) return;
  setPanelState(true);
  const audioEl = panel.querySelector('.yd-audio');
  if (audioEl) audioEl.textContent = metadata.audioStatus || '';
  paintCurrent();
  if (view.status === 'idle') scheduleSummary(view, AUTO_DELAY_MS);
}

function applySettings(value) {
  if (!value || typeof value !== 'object' || typeof value.autoSummary !== 'boolean' || value.status === 'error' || value.ok === false) return false;
  const wasEnabled = settingsReady && settings.autoSummary;
  settings.autoSummary = value.autoSummary;
  if (typeof value.autoAudio === 'boolean') settings.autoAudio = value.autoAudio;
  if (typeof value.region === 'string') settings.region = value.region;
  if (typeof value.category === 'string') settings.category = value.category;
  settingsReady = true;
  settingsRevision++;
  if (wasEnabled && !settings.autoSummary) {
    cancelScheduled(view);
    generation++;
    view = null;
  }
  postAudio();
  reconcile();
  return true;
}

async function loadInitialSettings() {
  const rev = settingsRevision;
  try {
    const value = await sendMsg('yd:get-settings');
    if (settingsRevision === rev) applySettings(value);
  } catch (e) {}
}

function beginNavigation() {
  navigating = true;
  cancelScheduled(view);
  generation++;
  view = null;
  metadata = null;
  removeOwnPanel();
  setPanelState(false);
}

function finishNavigation() {
  navigating = false;
  buildGuide();
  reconcile();
}

function removeOwnPanel() {
  const p = document.getElementById('yd-summary');
  if (p) p.remove();
}

function buildGuide(){
  const sections=document.querySelector('ytd-guide-renderer #sections');
  if(sections&&!document.getElementById('yd-guide-tools')){
    const sec=document.createElement('div');sec.id='yd-guide-tools';sec.className='yd-guide-section';
    const label=document.createElement('span');label.textContent='Ringo ツール';label.className='yd-label';
    sec.appendChild(label);
    const b1=document.createElement('button');b1.type='button';b1.className='yd-guide-button';
    makeButtonContent(b1,'trending','急上昇',18,'yd-guide-icon','yd-guide-text');
    b1.addEventListener('click',()=>document.dispatchEvent(new CustomEvent('yd:open-rankings')));
    sec.appendChild(b1);
    const b2=document.createElement('button');b2.type='button';b2.className='yd-guide-button';
    makeButtonContent(b2,'sparkle','Gemini に接続',18,'yd-guide-icon','yd-guide-text');
    b2.addEventListener('click',()=>runButtonAction(b2,'yd:connect','Gemini を開いています…'));
    sec.appendChild(b2);
    const b3=document.createElement('button');b3.type='button';b3.className='yd-guide-button';
    makeButtonContent(b3,'settings','設定',18,'yd-guide-icon','yd-guide-text');
    b3.addEventListener('click',()=>runButtonAction(b3,'yd:open-settings','設定を開いています…'));
    sec.appendChild(b3);
    const first=sections.firstElementChild;if(first&&first.nextSibling){sections.insertBefore(sec,first.nextSibling);}else{sections.appendChild(sec);}
  }

  const items=document.querySelector('ytd-mini-guide-renderer #items');
  if(items&&!document.getElementById('yd-mini-tools')){
    const mini=document.createElement('div');mini.id='yd-mini-tools';mini.className='yd-mini-section';
    const mb1=document.createElement('button');mb1.type='button';mb1.className='yd-guide-button';
    makeButtonContent(mb1,'trending','急上昇',20,'yd-guide-icon','yd-guide-text');
    mb1.addEventListener('click',()=>document.dispatchEvent(new CustomEvent('yd:open-rankings')));
    mini.appendChild(mb1);
    const mb2=document.createElement('button');mb2.type='button';mb2.className='yd-guide-button';
    makeButtonContent(mb2,'settings','設定',20,'yd-guide-icon','yd-guide-text');
    mb2.addEventListener('click',()=>runButtonAction(mb2,'yd:open-settings','設定を開いています…'));
    mini.appendChild(mb2);
    items.appendChild(mini);
  }
}

function postAudio(){window.postMessage({source:'youtube-desktop-ui',type:'audio-preference',enabled:settings.autoAudio},location.origin);}

window.addEventListener('message',(e)=>{
  if(e.source!==window)return;
  if(e.origin!==location.origin)return;
  const d=e.data;
  if(!d||d.source!=='youtube-desktop-player')return;
  if(typeof d.videoId==='string'&&d.videoId===currentVideoId()&&typeof d.live==='boolean'){
    metadata=d;
    postAudio();
    reconcile();
  }
});

chrome.storage.onChanged.addListener((changes,area)=>{
  if(area==='local'&&changes.settings){applySettings(changes.settings.newValue);}
});

document.addEventListener('yt-navigate-start',beginNavigation);
document.addEventListener('yt-navigate-finish',finishNavigation);

loadInitialSettings();

buildGuide();
setInterval(reconcile,1000);
setInterval(buildGuide,2000);
})();
