const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const assert = require('node:assert/strict');

const sourcePath = path.join(__dirname, '../extension/player.js');
const source = fs.readFileSync(sourcePath, 'utf8');

function harness() {
  let now = 1000;
  let id = 'abcdefghijk';
  let tracks = [{id: 'ja.4', displayName: {simpleText: '日本語'}, languageCode: 'ja-JP'}];
  let current = {id: 'en.4'};
  let response = {videoDetails: {isLive: false}};
  let fail = 0;
  let silent = false;

  const events = {};
  const timers = [];
  const posts = [];

  const player = {
    getVideoData: () => ({video_id: id, title: 'sample'}),
    getPlayerResponse: () => response,
    getAvailableAudioTracks: () => {reads++; return tracks;},
    getAudioTrack: () => current,
    setAudioTrack: track => {calls++; if (fail-- > 0) throw Error('not ready'); if (!silent) current = track;}
  };

  const loc = {origin: 'https://www.youtube.com', href: 'https://www.youtube.com/', pathname: '/', search: ''};

  let calls = 0;
  let reads = 0;

  const box = {
    location: loc,
    URL,
    Date: {now: () => now},
    console,
    document: {
      getElementById: () => player,
      querySelector: () => player,
      addEventListener: (k, f) => (events[k] ??= []).push(f)
    },
    setInterval: f => {timers.push(f); return timers.length;},
    clearInterval: () => {},
    setTimeout: f => {timers.push(f); return timers.length;},
    clearTimeout: () => {},
    addEventListener: (k, f) => (events[k] ??= []).push(f),
    postMessage: d => posts.push(d)
  };

  box.window = box;
  box.reviewEvents = events;
  const context = vm.createContext(box);
  vm.runInContext(source, context);

  return {
    timers,
    posts,
    get calls() {return calls;},
    get reads() {return reads;},
    get current() {return current;},
    go(v = 'abcdefghijk') {
      id = v;
      loc.href = 'https://www.youtube.com/watch?v=' + v;
      loc.pathname = '/watch';
      loc.search = '?v=' + v;
    },
    tick(ms = 1000) {
      now += ms;
      for (const f of [...timers]) f();
    },
    preference(enabled) {
      box.reviewEnabled = enabled;
      vm.runInContext("(reviewEvents.message||[]).forEach(f=>f({source:window,origin:location.origin,data:{source:'youtube-desktop-ui',type:'audio-preference',enabled:reviewEnabled}}))", context)
    },
    tracks(t) {tracks = t;},
    response(r) {response = r;},
    manual() {current = {id: 'en.4'};},
    fail(n) {fail = n;},
    silent(v) {silent = v;}
  };
}

let h = harness();
assert(h.timers.length > 0, 'must install when loaded on Home');

h.go();
h.tick();
assert.equal(h.calls, 1, 'home->watch selects Japanese');
assert.equal(h.posts.at(-1).videoId, 'abcdefghijk');

h.preference(true);
h.tick();
assert.equal(h.calls, 1, 'same preference must not reselect');

h.manual();
h.tick();
assert.equal(h.calls, 1, 'manual audio selection preserved');

h.go('ABCDEFGHIJK');
h.tick();
assert.equal(h.calls, 2, 'new video selects Japanese');

h.response({videoDetails: {isLive: true, isLiveContent: true}, microformat: {playerMicroformatRenderer: {liveBroadcastDetails: {isLiveNow: false, endTimestamp: '2026-01-01'}}}});
h.tick();
assert.equal(h.posts.at(-1).live, false, 'archive must not be live');

h.response({videoDetails: {isLive: true}, microformat: {playerMicroformatRenderer: {liveBroadcastDetails: {isLiveNow: true}}}});
h.tick();
assert.equal(h.posts.at(-1).live, true, 'active stream live');

h = harness();
h.tracks([]);
h.go();
h.tick();
h.tick();
h.tracks([{languageCode: 'ja-JP'}]);
h.tick();
assert.equal(h.calls, 1, 'retry tracks until available');

h = harness();
h.fail(1);
h.go();
h.tick();
h.tick();
assert.equal(h.calls, 2, 'setter failure must retry');

h = harness();
h.tracks([]);
h.go();
h.tick();
h.tick(26000);
let n = h.reads;
h.tick();
assert.equal(h.reads, n, 'stop reads after 25 second timeout');

h = harness();
h.preference(false);
h.go();
h.tick();
assert.equal(h.calls, 0, 'disabled audio preference');

h = harness();
h.tracks([{id: 'ja.4', displayName: {simpleText: '日本語'}}]);
h.go();
h.tick();
assert.equal(h.calls, 1, 'match by id when languageCode absent');

h = harness();
h.response({videoDetails: {isLive: true}});
h.go();
h.tick();
assert.equal(h.posts.at(-1).live, true, 'live true without microformat');

h = harness();
const nested = {id:'251;opaque',Nb:{name:'日本語',id:'ja.3',isDefault:false,isAutoDubbed:false},captionTracks:[]};
h.tracks([{id:'en.4',displayName:{simpleText:'English'},languageCode:'en-US'},nested]);
h.go();
h.tick();
assert.equal(h.calls, 1, 'nested track selected');
assert.equal(h.current, nested, 'strict identity nested Japanese track');
assert.equal(h.posts.at(-1).audioStatus,'日本語音声を選択済み');

h = harness();
const renamed = {id:'251;opaque-renamed',audioIdentity:{id:'ja-JP',name:'Japanese',audioIsDefault:false}};
h.tracks([renamed]);
h.go();
h.tick();
assert.equal(h.calls, 1, 'renamed audioIdentity property selected');

h = harness();
const eng = {id:'en.4',displayName:{simpleText:'English'},languageCode:'en-US',isDefault:true,captionTracks:[{id:'ja',name:'日本語',isDefault:true,url:'https://www.youtube.com/api/timedtext',languageCode:'ja'}],B:{id:'ja',name:'日本語',isDefault:true,url:'https://www.youtube.com/api/timedtext',languageCode:'ja'}};
h.tracks([eng]);
h.go();
h.tick();
assert.equal(h.calls, 0, 'English track with Japanese captions not selected');

h = harness();
const jp = {id:'ja.4',displayName:{simpleText:'日本語'},languageCode:'ja-JP'};
h.tracks([jp]);
h.go();
h.silent(true);
h.tick();
assert.equal(h.calls, 1, 'silent setter increments calls');
assert.notEqual(h.current, jp, 'silent setter does not assign current');
assert.notEqual(h.posts.at(-1).audioStatus,'日本語音声を選択済み');
h.silent(false);
h.tick();
assert.equal(h.calls, 2, 'retry after silent');
assert.equal(h.current, jp, 'selected after silent false');

console.log('player review scenarios passed');
