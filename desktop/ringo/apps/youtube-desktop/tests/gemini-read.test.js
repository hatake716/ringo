const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const source = fs.readFileSync(path.join(__dirname, '../extension/gemini.js'), 'utf8');
const VIDEO = 'aaaaaaaaAAA';
const CONVERSATION = 'https://gemini.google.com/app/conversation123';
const ORIGINAL = '概要本文と要点';

function makeEnv(turns) {
  let listener;
  let time = 0;
  const virtualDate = class extends Date { static now() { return time; } };
  const document = {
    body: {},
    querySelectorAll(selector) { return selector === '.conversation-container' ? turns : []; },
    getElementById() { return null; }, addEventListener() {},
  };
  const chrome = { runtime: {
    id: 'extension-id', onMessage: { addListener(fn) { listener = fn; } },
    sendMessage() { return Promise.resolve(); },
  }, storage: { local: { set() { return Promise.resolve(); } } } };
  const location = { href: CONVERSATION, origin:'https://gemini.google.com' };
  const window = { getComputedStyle: () => ({ display:'block', visibility:'visible' }),
    addEventListener() {}, postMessage() {} };
  window.parent = window;
  const sandbox = { chrome, document, window, location, URL, Date:virtualDate,
    sessionStorage: {getItem(){return null;}},
    YDSummaryFormat: {fromGemini() {return '## 概要\n\n- **要点**';}},
    setInterval: () => 1, clearInterval() {},
    setTimeout(callback, delay) { time += delay; queueMicrotask(callback); },
    clearTimeout() {}, Promise, console,
  };
  vm.runInNewContext(source, sandbox);
  function read(overrides = {}, sender = {id:'extension-id'}) {
    return new Promise(resolve => {
      const msg = {type:'yd:gemini-read', requestId:'r1', videoId:VIDEO,
        originalText:ORIGINAL, restoreUrl:CONVERSATION, ...overrides};
      const keepOpen = listener(msg, sender, resolve);
      if (keepOpen === false && sender.id !== 'extension-id') resolve(null);
    });
  }
  return { read };
}
function turn(video = VIDEO, text = ORIGINAL, structured = true) {
  const query = {textContent:`URL: https://www.youtube.com/watch?v=${video}`};
  const markdown = {nodeType:1, textContent:text, offsetParent:{}, parentElement:null,
    hidden:false, getAttribute(){return null;}, getClientRects(){return [{width:10,height:10}];}, closest(){return null;},
    querySelector(){return structured ? {} : null;}, querySelectorAll(){return [];}};
  const response = {querySelectorAll(selector){return selector === 'message-content .markdown' ? [markdown] : [];}};
  return {querySelectorAll(selector){if(selector==='user-query') return [query]; if(selector==='model-response') return [response]; return [];}};
}

test('reads the exact video and cached response, ignoring later unrelated turns', async () => {
  const env = makeEnv([turn(), turn('bbbbbbbbBBB', '別の応答')]);
  const result = await env.read();
  assert.equal(result.status, 'ok');
  assert.equal(result.text, '## 概要\n\n- **要点**');
});

test('line breaks in the saved text and the page are not part of the match', async () => {
  const result = await makeEnv([turn()]).read({ originalText: '概要\n本文と 要点\n' });
  assert.equal(result.status, 'ok');
});

test('does not restore another video, altered text, or ambiguous duplicate turns', async () => {
  for (const turns of [[turn('bbbbbbbbBBB')], [turn(VIDEO, '違う本文')], [turn(),turn()]]) {
    const result = await makeEnv(turns).read();
    assert.equal(result.status, 'error');
  }
});

test('requires the exact video id and trusted worker sender', async () => {
  const extended = turn(VIDEO + 'x');
  assert.equal((await makeEnv([extended]).read()).status, 'error');
  assert.equal(await makeEnv([turn()]).read({}, {id:'other'}), null);
  assert.equal((await makeEnv([turn()]).read({restoreUrl:'https://gemini.google.com/app/other'})).status, 'error');
});

test('does not mark a still-unstructured response as restored', async () => {
  const result = await makeEnv([turn(VIDEO, ORIGINAL, false)]).read();
  assert.equal(result.status, 'error');
});
