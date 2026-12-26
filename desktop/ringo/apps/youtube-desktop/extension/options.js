(function(){
  const ids = {
    region: 'region',
    category: 'category',
    autoAudio: 'autoAudio',
    autoSummary: 'autoSummary',
    youtubeApiKey: 'youtubeApiKey',
    save: 'save',
    connect: 'connect',
    clearCache: 'clearCache',
    status: 'status'
  };

  const el = (id) => document.getElementById(id);

  function setStatus(text, isError){
    const s = el('status');
    if(s){
      s.textContent = text;
      s.className = isError ? 'error' : (text ? 'ok' : '');
    }
  }

  async function load(){
    try{
      const res = await chrome.runtime.sendMessage({type:'yd:options-get'});
      if(res && typeof res === 'object'){
        const r = el('region');
        const c = el('category');
        const a = el('autoAudio');
        const s = el('autoSummary');
        const k = el('youtubeApiKey');
        if(r && typeof res.region === 'string') r.value = res.region;
        if(c && typeof res.category === 'string') c.value = res.category;
        if(a) a.checked = !!res.autoAudio;
        if(s) s.checked = !!res.autoSummary;
        if(k && typeof res.youtubeApiKey === 'string') k.value = res.youtubeApiKey;
      }
    }catch(e){
      setStatus('読み込みエラー', true);
    }
  }

  async function save(){
    const r = el('region');
    const c = el('category');
    const a = el('autoAudio');
    const s = el('autoSummary');
    const k = el('youtubeApiKey');
    if(!r || !c || !a || !s || !k){ setStatus('要素が見つかりません', true); return; }
    const values = {
      region: r.value,
      category: c.value,
      autoAudio: !!a.checked,
      autoSummary: !!s.checked,
      youtubeApiKey: String(k.value).trim()
    };
    try{
      const res = await chrome.runtime.sendMessage({type:'yd:options-set', values});
      if(res && res.status!=='error' && typeof res.region==='string'){ setStatus('保存しました'); }
      else{ setStatus('保存エラー', true); }
    }catch(e){
      setStatus('保存エラー', true);
    }
  }

  async function connect(){
    try{
      const res = await chrome.runtime.sendMessage({type:'yd:connect'});
      if(res && res.ok){ setStatus('Geminiタブを開きました'); }
      else{ setStatus('接続エラー', true); }
    }catch(e){
      setStatus('接続エラー', true);
    }
  }

  async function clearCache(){
    try{
      const res = await chrome.runtime.sendMessage({type:'yd:clear-cache'});
      if(res && res.ok){ setStatus('キャッシュをクリアしました'); }
      else{ setStatus('クリアエラー', true); }
    }catch(e){
      setStatus('クリアエラー', true);
    }
  }

  document.addEventListener('DOMContentLoaded', function(){
    load();
    const saveBtn = el('save');
    if(saveBtn) saveBtn.addEventListener('click', save);
    const connectBtn = el('connect');
    if(connectBtn) connectBtn.addEventListener('click', connect);
    const clearBtn = el('clearCache');
    if(clearBtn) clearBtn.addEventListener('click', clearCache);
  });
})();
