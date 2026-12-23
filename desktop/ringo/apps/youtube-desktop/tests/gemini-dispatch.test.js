// Dispatch-path harness: load gemini-popup.js inside a fresh vm context
// per case, with fake chrome APIs. Starting point: tests/gemini-minimize.test.js.
//
// Three sequential cases in one script, each with a fresh environment:
//   Case 1: first ping rejects "Could not establish connection. Receiving end
//           does not exist.", second ping returns ok. run() must return a
//           valid response, tabs.get must yield a trusted URL, exactly 2
//           pings, exactly 1 run send, status ok, tabs.get before
//           windows.remove.
//   Case 2: ping succeeds, run send throws. Exactly 1 run send, response
//           retryable === false.
//   Case 3: valid response, tabs.get after dispatch returns
//           https://evil.example/app. status 'error', retryable false,
//           exactly 1 run send.
//
// No vm probes, no source edits. chrome is defined BEFORE vm.runInNewContext.
// Budget >= 3000ms per case because the minimize path mandates >=250ms waits.

const fs = require('fs');
const path = require('path');
const vm = require('vm');
const assert = require('node:assert/strict');

const SRC = fs.readFileSync(path.join(__dirname, '../extension/gemini-popup.js'), 'utf8');

// Canonical request: 11-char video id, prompt contains canonical watch URL.
const VIDEO_ID = 'aaaaaaaaAAA';
const CANONICAL_URL = 'https://www.youtube.com/watch?v=' + VIDEO_ID;

function makeRequest(id) {
  return {
    requestId: id,
    videoId: VIDEO_ID,
    title: 't',
    prompt: 'summarize ' + CANONICAL_URL,
  };
}

// One fresh environment per case. Records every sendMessage event with an
// explicit sequence number so send order can be asserted.
function makeEnv(options) {
  const events = [];        // { seq, kind, url? } — every observable call
  const sends = [];         // every chrome.tabs.sendMessage event
  const pings = [];         // yd:gemini-ping sends
  const runs = [];          // yd:gemini-run sends
  let seq = 0;

  function record(kind, extra) {
    seq += 1;
    const ev = { seq, kind };
    if (extra) Object.assign(ev, extra);
    events.push(ev);
    return ev;
  }

  const created = { t: 0 };
  let windowState = 'normal';
  let windowExists = true;

  const chrome = {
    storage: {
      session: {
        get: async () => ({}),
        set: async () => {},
        remove: async () => {},
      },
    },
    alarms: {
      onAlarm: { addListener: () => {} },
      create: async () => {},
      clear: async () => {},
    },
    windows: {
      create: async () => {
        record('windows.create');
        created.t = Date.now();
        return { id: 42, tabs: [{ id: 7 }] };
      },
      update: async (id, opts) => {
        record('windows.update');
        // Wayland behavior: immediate update does not minimize; succeeds
        // >=250ms after create (same as the minimize harness).
        if (Date.now() - created.t >= 250) windowState = 'minimized';
        return { id, state: windowState };
      },
      get: async (id) => {
        record('windows.get');
        if (!windowExists) throw new Error('No window with ID ' + id);
        // Mock windows.get returns minimized (once the update has landed).
        return { id, state: windowState };
      },
      remove: async (id) => {
        record('windows.remove');
        windowExists = false;
        return { id };
      },
    },
    tabs: {
      get: async (id) => {
        const ev = record('tabs.get');
        if (options.redirectUrl) {
          ev.url = options.redirectUrl;
          return { id, url: options.redirectUrl, status: 'complete' };
        }
        if (options.evilAfterDispatch && runs.length >= 1) {
          ev.url = 'https://evil.example/app';
          return { id, url: 'https://evil.example/app' };
        }
        ev.url = 'https://gemini.google.com/app';
        return { id, url: 'https://gemini.google.com/app' };
      },
      sendMessage: async (tabId, msg) => {
        if (msg.type === 'yd:gemini-ping') {
          pings.push(record('ping', { type: 'yd:gemini-ping' }));
          sends.push(pings[pings.length - 1]);
          if (pings.length === 1 && options.firstPingRejects) {
            throw new Error('Could not establish connection. Receiving end does not exist.');
          }
          return { ok: true };
        }
        if (msg.type === 'yd:gemini-run') {
          runs.push(record('run', { type: 'yd:gemini-run' }));
          sends.push(runs[runs.length - 1]);
          if (options.runSendThrows) {
            throw new Error('Extension context invalidated.');
          }
          return {
            requestId: msg.requestId,
            videoId: msg.videoId,
            status: 'ok',
            text: 'summary',
          };
        }
        return null;
      },
    },
  };

  // chrome is defined BEFORE vm.runInNewContext is called by the caller.
  const sandbox = {
    chrome,
    YDGemini: { registerManagedTab: async () => {}, unregisterManagedTab: async () => {} },
    URL,
    Date,
    setTimeout,
    clearTimeout,
    Promise,
  };

  return { sandbox, events, sends, pings, runs };
}

function indexOfEvent(events, kind) {
  for (const ev of events) {
    if (ev.kind === kind) return ev.seq;
  }
  return -1;
}

async function runCase(name, options, assertions) {
  const env = makeEnv(options);
  const ctx = vm.createContext(env.sandbox);
  vm.runInNewContext(SRC, ctx);

  const t0 = Date.now();
  const res = await ctx.YDGeminiFrame.run(makeRequest(name), 10000);
  const dt = Date.now() - t0;

  console.log(`[${name}] result:`, JSON.stringify(res));
  console.log(`[${name}] send events (explicit order):`,
    env.events.filter((e) => e.type).map((e) => `${e.seq}:${e.type}`).join(', '));
  console.log(`[${name}] all events (explicit order):`,
    env.events.map((e) => `${e.seq}:${e.kind}${e.url ? '(' + e.url + ')' : ''}`).join(', '));
  console.log(`[${name}] pings=${env.pings.length} runs=${env.runs.length} elapsed ms=${dt}`);

  // Mandatory >=250ms minimize budget must be respected.
  assert.ok(dt >= 250, `${name}: elapsed ${dt}ms must be >= 250ms`);
  // Test budget: >=3000ms headroom for the mandatory waits.
  assert.ok(dt <= 3000, `${name}: elapsed ${dt}ms exceeded 3000ms budget`);

  await assertions(res, env);
  console.log(`[${name}] PASS`);
}

(async () => {
  // Case 1: first ping rejects (receiver missing), second ping ok.
  await runCase('case1', { firstPingRejects: true }, (res, env) => {
    assert.equal(env.pings.length, 2, 'case1: exactly 2 pings');
    assert.equal(env.runs.length, 1, 'case1: exactly 1 run send');
    assert.equal(res.status, 'ok', 'case1: status ok');
    assert.equal(res.text, 'summary', 'case1: text preserved');
    assert.equal(res.url, 'https://gemini.google.com/app', 'case1: trusted URL returned');
    // tabs.get happened before windows.remove.
    const tabsGet = indexOfEvent(env.events, 'tabs.get');
    const windowsRemove = indexOfEvent(env.events, 'windows.remove');
    assert.ok(tabsGet !== -1, 'case1: tabs.get happened');
    assert.ok(windowsRemove !== -1, 'case1: windows.remove happened');
    assert.ok(tabsGet < windowsRemove, 'case1: tabs.get before windows.remove');
    // Run send must occur after the trusted tabs.get, exactly once.
    const runSeq = env.runs[0].seq;
    assert.ok(runSeq > tabsGet, 'case1: run send after trusted tabs.get');
    assert.equal(env.runs.length, 1, 'case1: no run retry after send');
  });

  // Case 2: ping succeeds, run send throws.
  await runCase('case2', { runSendThrows: true }, (res, env) => {
    assert.equal(env.pings.length, 1, 'case2: ping succeeded once');
    assert.equal(env.runs.length, 1, 'case2: run send exactly once, never retried');
    assert.equal(res.status, 'error', 'case2: status error');
    assert.equal(res.retryable, false, 'case2: dispatched session is not retryable');
  });

  // Case 3: valid response, tabs.get after dispatch returns evil URL.
  await runCase('case3', { evilAfterDispatch: true }, (res, env) => {
    assert.equal(env.runs.length, 1, 'case3: run send exactly once');
    assert.equal(res.status, 'error', 'case3: status error');
    assert.equal(res.retryable, false, 'case3: dispatched session is not retryable');
    assert.equal(res.url, undefined, 'case3: untrusted URL never returned');
    // The post-dispatch tabs.get must have reported the evil URL.
    const evil = env.events.find((e) => e.kind === 'tabs.get' && e.url === 'https://evil.example/app');
    assert.ok(evil, 'case3: tabs.get after dispatch returned https://evil.example/app');
    assert.ok(evil.seq > env.runs[0].seq, 'case3: evil tabs.get happened after dispatch');
  });

  // Case 4: ping loop sees the Google confirmation page (/sorry/index) and
  // reports it immediately: no pings, no runs, error, not retryable.
  await runCase('case4-sorry-index',
    { redirectUrl: 'https://www.google.com/sorry/index' },
    (res, env) => {
      assert.equal(res.status, 'error', 'case4: status error');
      assert.equal(res.retryable, false, 'case4: not retryable');
      assert.ok(res.message && res.message.indexOf('Geminiに接続') !== -1,
        'case4: message contains Geminiに接続');
      assert.equal(env.pings.length, 0, 'case4: 0 pings');
      assert.equal(env.runs.length, 0, 'case4: 0 runs');
    });

  // Case 5: ping loop sees the Google sign-in page: login status, no pings,
  // no runs.
  await runCase('case5-signin',
    { redirectUrl: 'https://accounts.google.com/signin' },
    (res, env) => {
      assert.equal(res.status, 'login', 'case5: status login');
      assert.ok(res.message && res.message.indexOf('Geminiに接続') !== -1,
        'case5: message contains Geminiに接続');
      assert.equal(env.pings.length, 0, 'case5: 0 pings');
      assert.equal(env.runs.length, 0, 'case5: 0 runs');
    });

  // Case 6: exact /sorry path (no trailing /index) is also terminal.
  await runCase('case6-sorry-exact',
    { redirectUrl: 'https://www.google.com/sorry' },
    (res, env) => {
      assert.equal(res.status, 'error', 'case6: status error');
      assert.equal(res.retryable, false, 'case6: not retryable');
      assert.ok(res.message && res.message.indexOf('Geminiに接続') !== -1,
        'case6: message contains Geminiに接続');
      assert.equal(env.pings.length, 0, 'case6: 0 pings');
      assert.equal(env.runs.length, 0, 'case6: 0 runs');
    });

  console.log('ALL CASES PASS');
  process.exit(0);
})().catch((err) => {
  console.error('FAIL:', err && err.message ? err.message : err);
  process.exit(1);
});