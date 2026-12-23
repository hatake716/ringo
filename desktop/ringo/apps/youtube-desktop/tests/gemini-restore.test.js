const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const providerSource = fs.readFileSync(path.join(__dirname, '../extension/gemini-provider.js'), 'utf8');
const bridgeSource = fs.readFileSync(path.join(__dirname, '../extension/gemini-popup.js'), 'utf8');
const VIDEO = 'aaaaaaaaAAA';
const URL_OK = 'https://gemini.google.com/app/conversation123';
const original = { text: '昔の要約本文', url: URL_OK, ts: Date.now() - 1000 };
const copy = value => JSON.parse(JSON.stringify(value));
function makeProvider(entry, run, source = providerSource) {
  let data = { summaries: { [VIDEO]: copy(entry) } };
  let count = 0;
  const chrome = {
    storage: { local: {
      get: async key => key === 'summaries' ? { summaries: copy(data.summaries || {}) } : {},
      set: async (object, cb) => { Object.assign(data, copy(object)); if (cb) cb(); },
      remove: async key => { delete data[key]; },
    } },
    tabs: { onRemoved: { addListener() {} } }, runtime: {},
  };
  const context = vm.createContext({ chrome, URL, Date, Promise, setTimeout, clearTimeout,
    crypto: { randomUUID: () => 'request-' + (++count) },
    YDGeminiFrame: { run },
  });
  vm.runInContext(source, context);
  return { api: context.YDGemini, chrome, getData: () => data };
}
const summarize = api => api.summarize({videoId: VIDEO, title: 'test', force: false});

test('legacy cache is restored from its conversation without submitting a prompt', async () => {
  let calls = 0;
  const env = makeProvider(original, async request => {
    calls++;
    assert.equal(request.restoreUrl, URL_OK);
    assert.equal(request.originalText, original.text);
    assert.equal(request.prompt, '');
    return { status: 'ok', requestId: request.requestId, videoId: VIDEO, text: '## 見出し\n\n- **要点**' };
  });
  const result = await summarize(env.api);
  assert.equal(result.text, '## 見出し\n\n- **要点**');
  assert.equal(env.getData().summaries[VIDEO].formatVersion, 2);
  assert.equal(env.getData().summaries[VIDEO].ts, original.ts);
  assert.equal((await summarize(env.api)).text, result.text);
  assert.equal(calls, 1);
});

test('a plain-text fallback is not falsely marked as structured', async () => {
  const env = makeProvider(original, async request => ({status:'ok', requestId:request.requestId,
    videoId:VIDEO, text:'構造を取得できなかった応答', url:URL_OK, formatVersion:0}));
  const result = await env.api.summarize({videoId:VIDEO, title:'test', force:true});
  assert.equal(result.status, 'ok');
  assert.equal(env.getData().summaries[VIDEO].formatVersion, 0);
});

test('restore failure returns the saved text and avoids an immediate retry', async () => {
  let calls = 0;
  const env = makeProvider(original, async () => { calls++; return {status:'error'}; });
  assert.equal((await summarize(env.api)).text, original.text);
  assert.equal((await summarize(env.api)).text, original.text);
  assert.equal(calls, 1);
  assert.equal(env.getData().summaries[VIDEO].formatVersion, undefined);
});

test('untrusted conversation URLs are never opened', async () => {
  for (const url of ['https://evil.example/app/one', 'https://gemini.google.com/app/one?x=1', 'https://user@gemini.google.com/app/one']) {
    let calls = 0;
    const env = makeProvider({...original, url}, async () => { calls++; });
    assert.equal((await summarize(env.api)).text, original.text);
    assert.equal(calls, 0);
  }
});

test('clearing cache while restoring cannot recreate or return stale data', async () => {
  let finish, started;
  const ready = new Promise(resolve => { started = resolve; });
  const env = makeProvider(original, request => new Promise(resolve => {
    finish = () => resolve({status:'ok', requestId:request.requestId, videoId:VIDEO, text:'## 見出し'});
    started();
  }));
  const pending = summarize(env.api);
  await ready;
  await env.api.clearCache();
  finish();
  assert.equal((await pending).status, 'error');
  assert.equal(env.getData().summaries, undefined);
});

test('a newer cached summary wins when restoration finishes late', async () => {
  let finish, started;
  const ready = new Promise(resolve => { started = resolve; });
  const env = makeProvider(original, request => new Promise(resolve => {
    finish = () => resolve({status:'ok', requestId:request.requestId, videoId:VIDEO, text:'## 古い要約'});
    started();
  }));
  const pending = summarize(env.api);
  await ready;
  env.getData().summaries[VIDEO] = {text:'新しい要約', url:URL_OK, ts:Date.now(), formatVersion:2};
  finish();
  assert.equal((await pending).text, '新しい要約');
  assert.equal(env.getData().summaries[VIDEO].text, '新しい要約');
});

test('a stalled cache read cannot permanently block subsequent cache clearing', async () => {
  const env = makeProvider(original, async request => ({status:'ok', requestId:request.requestId,
    videoId:VIDEO, text:'## 見出し'}));
  const get = env.chrome.storage.local.get;
  let reads = 0;
  env.chrome.storage.local.get = key => ++reads === 2 ? new Promise(() => {}) : get(key);
  assert.equal((await summarize(env.api)).text, original.text);
  await env.api.clearCache();
  assert.equal(env.getData().summaries, undefined);
});

test('a failed cache clear is not reported as successful', async () => {
  const env = makeProvider(original, async () => ({status:'error'}));
  env.chrome.storage.local.remove = async () => { throw Error('storage unavailable'); };
  await assert.rejects(env.api.clearCache(), /storage unavailable/);
});

test('queue timeout does not return text cleared while waiting', async () => {
  const fastSource = providerSource.replace('const OVERALL_DEADLINE = 180000;', 'const OVERALL_DEADLINE = 120;');
  const env = makeProvider(original, () => new Promise(() => {}), fastSource);
  const first = env.api.summarize({videoId:'bbbbbbbbBBB', title:'test', force:true});
  await new Promise(resolve => setTimeout(resolve, 10));
  const waiting = summarize(env.api);
  await new Promise(resolve => setTimeout(resolve, 10));
  await env.api.clearCache();
  assert.equal((await waiting).status, 'error');
  await first;
  assert.equal(env.getData().summaries, undefined);
});

test('bridge opens the exact trusted conversation, reads once, then closes', async () => {
  const events = [];
  const session = {};
  let exists = true;
  const chrome = {
    storage: { session: { get: async () => ({...session}), set: async value => Object.assign(session, value),
      remove: async key => { delete session[key]; } } },
    alarms: { onAlarm: {addListener(){}}, create: async()=>{}, clear: async()=>{} },
    windows: {
      create: async opts => { events.push(['create',opts.url]); return {id:42,tabs:[{id:7}]}; },
      update: async()=>({state:'minimized'}), get: async()=>{if(!exists) throw Error('No window with id'); return {state:'minimized'};},
      remove: async()=>{exists=false;events.push(['close']);},
    },
    tabs: { get: async()=>({url:URL_OK,status:'complete'}), sendMessage: async (_id, message) => {
      events.push([message.type]);
      if (message.type === 'yd:gemini-ping') return {ok:true};
      assert.equal(message.originalText, original.text);
      return {status:'ok',requestId:message.requestId,videoId:message.videoId,text:'## 要約'};
    } },
  };
  const context = vm.createContext({chrome, URL, Date, Promise, setTimeout, clearTimeout,
    YDGemini: {registerManagedTab(){},unregisterManagedTab(){}}});
  vm.runInContext(bridgeSource, context);
  const request = {requestId:'restore1',videoId:VIDEO,title:'',prompt:'',restoreUrl:URL_OK,originalText:original.text};
  const result = await context.YDGeminiFrame.run(request,5000);
  assert.equal(result.status,'ok');
  assert.deepEqual(events.map(event=>event[0]),['create','yd:gemini-ping','yd:gemini-read','close']);
  assert.equal(events[0][1], URL_OK);
  const bad = await context.YDGeminiFrame.run({...request,restoreUrl:'https://evil.example/app/x'},5000);
  assert.equal(bad.status,'error');
  assert.equal(events.length,4);
});
