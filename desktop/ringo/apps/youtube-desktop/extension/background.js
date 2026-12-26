const DEFAULTS={region:'JP',category:'music',autoAudio:true,autoSummary:true,youtubeApiKey:''};
importScripts('charts-provider.js','ranking-provider.js','gemini-popup.js','gemini-provider.js');
const REGIONS=['JP','US','GB','KR','TW','DE','FR','IN','BR','CA','AU'];
const CATEGORIES=['music','gaming','movies','all'];
const VID_RE=/^[a-zA-Z0-9_-]{11}$/;
const alarmName='yd-refresh';
const THEME_HOST_NAME='org.ringo.youtube_theme';
const THEME_CACHE_MS=1500;
let cachedTheme=null;
let cachedThemeAt=0;
let themeInflight=null;

function isValidThemePayload(v){
  return Boolean(v&&typeof v==='object'&&v.version===1&&v.light&&typeof v.light==='object'&&v.dark&&typeof v.dark==='object');
}

async function getRingoTheme(force){
  if(!force&&cachedTheme&&Date.now()-cachedThemeAt<THEME_CACHE_MS)return cachedTheme;
  if(!force&&themeInflight)return themeInflight;
  const run=(async()=>{
    try{
      if(typeof chrome.runtime.sendNativeMessage==='function'){
        const res=await chrome.runtime.sendNativeMessage(THEME_HOST_NAME,{type:'get-theme'});
        if(isValidThemePayload(res)){
          cachedTheme=res;
          cachedThemeAt=Date.now();
          await chrome.storage.local.set({ringoTheme:res}).catch(()=>{});
          return res;
        }
      }
    }catch(e){}
    try{
      const stored=await chrome.storage.local.get(['ringoTheme']);
      if(isValidThemePayload(stored&&stored.ringoTheme)){
        cachedTheme=stored.ringoTheme;
        return cachedTheme;
      }
    }catch(e){}
    return cachedTheme||null;
  })();
  if(!force)themeInflight=run;
  try{return await run;}finally{if(themeInflight===run)themeInflight=null;}
}

function isOptions(sender){
  if(sender.id!==chrome.runtime.id)return false;
  if(sender.frameId!==0&&sender.frameId!==undefined)return false;
  return sender.url===chrome.runtime.getURL('options.html');
}
function isYoutube(sender){
  if(sender.id!==chrome.runtime.id)return false;
  if(sender.frameId!==0)return false;
  try{const u=new URL(sender.url);return u.origin==='https://www.youtube.com';}catch(e){return false;}
}
function isGemini(sender){
  if(sender.id!==chrome.runtime.id)return false;
  if(sender.frameId!==0)return false;
  try{const u=new URL(sender.url);return u.origin==='https://gemini.google.com';}catch(e){return false;}
}

function normalizeSettings(v){
  const out={};
  if(typeof v.region==='string'&&REGIONS.includes(v.region))out.region=v.region;
  if(typeof v.category==='string'&&CATEGORIES.includes(v.category))out.category=v.category;
  if(typeof v.autoAudio==='boolean')out.autoAudio=v.autoAudio;
  if(typeof v.autoSummary==='boolean')out.autoSummary=v.autoSummary;
  if(typeof v.youtubeApiKey==='string'){const k=v.youtubeApiKey.trim();if(k.length<=200)out.youtubeApiKey=k;}
  return out;
}
function publicSettings(s){return{region:s.region,category:s.category,autoAudio:s.autoAudio,autoSummary:s.autoSummary,hasYoutubeApiKey:!!s.youtubeApiKey};}

async function getSettings(){
  const r=await chrome.storage.local.get(['settings']);
  const s=r.settings||{};
  return Object.assign({},DEFAULTS,normalizeSettings(s));
}
async function setSettings(partial){
  const cur=await getSettings();
  const n=normalizeSettings(partial);
  const merged=Object.assign({},cur,n);
  await chrome.storage.local.set({settings:merged});
  return publicSettings(merged);
}

function validateSummaryReq(m,sender,currentUrl){
  if(!isYoutube(sender))return{ok:false,msg:'YouTubeページで実行してください。'};
  const vid=m.videoId;
  if(typeof vid!=='string'||!VID_RE.test(vid))return{ok:false,msg:'動画IDが無効です。'};
  const title=typeof m.title==='string'?m.title.slice(0,300):'';
  const force=m.force===true;
  if(typeof currentUrl!=='string'||currentUrl.length===0)return{ok:false,msg:'現在のURLが取得できません。'};
  let u;
  try{
    u=new URL(currentUrl);
  }catch(e){
    return{ok:false,msg:'現在のURLが不正です。'};
  }
  if(u.origin!=='https://www.youtube.com')return{ok:false,msg:'YouTubeページで実行してください。'};
  if(u.pathname!=='/watch')return{ok:false,msg:'動画ページで実行してください。',retryable:true};
  const v=u.searchParams.get('v');
  if(v!==vid)return{ok:false,msg:'動画IDが一致しません。',retryable:true};
  return{ok:true,vid,title,force};
}

async function handleSummary(m,sender){
  if(!isYoutube(sender))return{status:'error',message:'YouTubeページで実行してください。'};
  if(!sender.tab||!Number.isInteger(sender.tab.id))return{status:'error',message:'動画タブを確認できませんでした。動画を開き直して再試行してください。'};
  let currentUrl;
  try{
    const tab=await chrome.tabs.get(sender.tab.id);
    currentUrl=tab.url;
  }catch(e){
    return{status:'error',message:'動画タブを確認できませんでした。動画を開き直して再試行してください。',retryable:true};
  }
  const v=validateSummaryReq(m,sender,currentUrl);
  if(!v.ok)return{status:'error',message:v.msg,retryable:v.retryable===true};
  const settings=await getSettings();
  if(!settings.autoSummary&&!v.force)return{status:'error',message:'自動要約が無効です。再試行ボタンで要約できます。'};
  try{
    const r=await YDGemini.summarize({videoId:v.vid,title:v.title,force:v.force,sourceTabId:sender.tab.id});
    return r;
  }catch(e){
    return{status:'error',message:String(e&&e.message||e)};
  }
}

async function handleRankings(m,sender){
  if(!isYoutube(sender)&&!isOptions(sender))return{items:[],mode:'error',notice:'sender not allowed',message:'sender not allowed'};
  const settings=await getSettings();
  let region=settings.region;
  let category=settings.category;
  if(typeof m.region==='string'){
    if(REGIONS.includes(m.region))region=m.region;
    else return{items:[],mode:'error',notice:'invalid region',message:'invalid region'};
  }
  if(typeof m.category==='string'){
    if(CATEGORIES.includes(m.category))category=m.category;
    else return{items:[],mode:'error',notice:'invalid category',message:'invalid category'};
  }
  if(category==='all'){
    if(!settings.youtubeApiKey)return{items:[],mode:'error',notice:'「公式人気（API）」カテゴリにはYouTube Data APIキーが必要です。設定で入力してください。',message:'missing key'};
  }
  try{
    return await YDRanking.get(region,category);
  }catch(e){
    return{items:[],mode:'error',notice:'取得に失敗しました',message:String(e&&e.message||e)};
  }
}

async function handleConnect(sender){
  let tabId=sender.tab?.id;
  if(tabId===undefined){
    const tabs=await chrome.tabs.query({active:true,lastFocusedWindow:true});
    if(tabs.length>0)tabId=tabs[0].id;
  }
  if(typeof tabId!=='number')return{ok:false,message:'接続元タブが特定できません'};
  return await YDGemini.connect(tabId);
}

chrome.runtime.onMessage.addListener((m,sender,sendResponse)=>{
  const type=m&&m.type;
  let promise=null;
  if(type==='yd:get-settings'){
    if(!isYoutube(sender)&&!isOptions(sender)){sendResponse({status:'error',message:'sender not allowed'});return false;}
    promise=getSettings().then(s=>publicSettings(s));
  }else if(type==='yd:options-get'){
    if(!isOptions(sender)){sendResponse({status:'error',message:'not options origin'});return false;}
    promise=getSettings();
  }else if(type==='yd:set-settings'){
    if(!isYoutube(sender)&&!isOptions(sender)){sendResponse({status:'error',message:'sender not allowed'});return false;}
    const v=Object.assign({},m.values||{});
    delete v.youtubeApiKey;
    promise=setSettings(v);
  }else if(type==='yd:options-set'){
    if(!isOptions(sender)){sendResponse({status:'error',message:'not options origin'});return false;}
    promise=setSettings(m.values||{});
  }else if(type==='yd:summary'){
    promise=handleSummary(m,sender);
  }else if(type==='yd:rankings'){
    promise=handleRankings(m,sender);
  }else if(type==='yd:connect'){
    if(!isYoutube(sender)&&!isOptions(sender)){sendResponse({status:'error',message:'sender not allowed'});return false;}
    promise=handleConnect(sender);
  }else if(type==='yd:return-youtube'){
    if(!isGemini(sender)){sendResponse({ok:false,message:'接続元が不正です'});return false;}
    if(!sender.tab||typeof sender.tab.id!=='number'){sendResponse({ok:false,message:'接続元が不正です'});return false;}
    promise=YDGemini.returnToYoutube(sender.tab.id);
  }else if(type==='yd:open-settings'){
    if(!isYoutube(sender)&&!isOptions(sender)){sendResponse({status:'error',message:'sender not allowed'});return false;}
    promise=(async()=>{try{await chrome.runtime.openOptionsPage();const optionsURL=chrome.runtime.getURL('options.html');const deadline=Date.now()+3000; let tab=null; while(Date.now()<deadline){const tabs=await chrome.tabs.query({url:optionsURL});tab=tabs.find(t=>t.url===optionsURL&&typeof t.id==='number'&&typeof t.windowId==='number');if(tab)break; const remaining=deadline-Date.now();if(remaining<=0)break; await new Promise(resolve=>setTimeout(resolve,Math.min(150,remaining)));}if(!tab)throw new Error('設定画面を見つけられませんでした');await chrome.tabs.update(tab.id,{active:true});await chrome.windows.update(tab.windowId,{focused:true});return{ok:true};}catch(e){return{ok:false,message:String(e&&e.message||'設定画面を開けませんでした。再試行してください。')};}})();
  }else if(type==='yd:clear-cache'){
    if(!isOptions(sender)){sendResponse({status:'error',message:'not options origin'});return false;}
    promise=YDGemini.clearCache().then(()=>({ok:true}));
  }else if(type==='yd:gemini-heartbeat'){
    if(!isGemini(sender)){sendResponse({ok:false});return false;}
    if(!sender.tab){sendResponse({ok:false});return false;}
    const tabId=sender.tab.id;
    promise=Promise.resolve({ok:YDGemini.isManagedTab(tabId)});
  }else if(type==='yd:get-theme'){
    if(!isYoutube(sender)&&!isOptions(sender)&&!isGemini(sender)){sendResponse({status:'error',message:'sender not allowed'});return false;}
    promise=getRingoTheme(m&&m.force===true).then(theme=>({ok:!!theme,theme:theme||null}));
  }else{
    sendResponse({status:'error',message:'unknown type'});
    return false;
  }
  promise.then(r=>sendResponse(r)).catch(e=>sendResponse({status:'error',message:String(e&&e.message||e)}));
  return true;
});

chrome.alarms.create(alarmName,{periodInMinutes:5});
chrome.alarms.onAlarm.addListener(async a=>{
  if(a.name!==alarmName)return;
  const s=await getSettings();
  try{await YDRanking.get(s.region,s.category);}catch(e){console.log('ranking refresh failed');}
  getRingoTheme(true).catch(()=>{});
});

chrome.runtime.onInstalled.addListener(async()=>{
  const s=await getSettings();
  await chrome.storage.local.set({settings:s});
  getRingoTheme(true).catch(()=>{});
});

if(chrome.runtime.onStartup){
  chrome.runtime.onStartup.addListener(()=>{getRingoTheme(true).catch(()=>{});});
}

if(typeof module!=='undefined')module.exports={normalizeSettings,publicSettings,validateSummaryReq};
