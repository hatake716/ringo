// Startup-sweep + alarm harness: load gemini-popup.js inside a fresh vm
// context per case, with fake chrome APIs. Starting point:
// tests/gemini-dispatch.test.js.
//
// Four sequential cases in one script, each with a fresh environment. The
// storage.session.get mock always returns an expired record keyed
// 'yd:gemini-popup:42' = {windowId:42, tabId:7, deadline:Date.now()-1} plus
// an unrelated 'yd:connection:88' record that must never be touched.
//
//   Case 1: windows.get throws Error('temporary backend failure') (not the
//           missing-window wording): record retained, no windows.remove,
//           alarms.create called with 'yd:gemini-popup:42' and when > now.
//   Case 2: windows.get succeeds, windows.remove rejects: record retained,
//           same alarm re-created.
//   Case 3: windows.get succeeds, windows.remove succeeds: exactly window 42
//           removed, record removed, alarm cleared.
//   Case 4: windows.get throws 'No window with id: 42' (confirmed missing):
//           record removed, alarm cleared, no windows.remove call.
//
// The alarm listener must be registered synchronously during evaluation,
// before any await. The startup sweep runs asynchronously, so each case
// polls bounded for completion.
//
// No vm probes, no source edits, no real Chrome, no network. chrome and
// YDGemini are defined BEFORE vm.runInNewContext.

const fs = require('fs');
const path = require('path');
const vm = require('vm');
const assert = require('node:assert/strict');

const SRC = fs.readFileSync(path.join(__dirname, '../extension/gemini-popup.js'), 'utf8');

const POPUP_KEY = 'yd:gemini-popup:42';
const POPUP_ALARM = 'yd:gemini-popup:42';
const UNRELATED_KEY = 'yd:connection:88';

// One fresh environment per case. The sweep is triggered by the script's
// own startup sweep; we observe storage/windows/alarm calls.
function makeEnv(options) {
  // Live copy of the session storage; the sweep mutates it via remove().
  const storage = {};
  storage[POPUP_KEY] = { windowId: 42, tabId: 7, deadline: Date.now() - 1 };
  storage[UNRELATED_KEY] = { windowId: 88, tabId: 9, deadline: Date.now() + 60000 };

  const removedKeys = [];
  const alarmsCreated = [];   // { name, when }
  const alarmsCleared = [];   // names
  const windowsRemoved = [];  // ids
  const listeners = [];       // onAlarm listeners registered synchronously

  const chrome = {
    storage: {
      session: {
        get: async () => {
          // Return a snapshot copy so the sweep cannot mutate storage
          // except through remove().
          const snap = {};
          for (const k of Object.keys(storage)) snap[k] = { ...storage[k] };
          return snap;
        },
        set: async () => {},
        remove: async (key) => {
          removedKeys.push(key);
          delete storage[key];
        },
      },
    },
    alarms: {
      onAlarm: {
        addListener: (fn) => { listeners.push(fn); },
      },
      create: async (name, alarmInfo) => {
        alarmsCreated.push({ name, when: alarmInfo && alarmInfo.when });
      },
      clear: async (name) => {
        alarmsCleared.push(name);
      },
    },
    windows: {
      create: async () => ({ id: 42, tabs: [{ id: 7 }] }),
      update: async (id) => ({ id, state: 'minimized' }),
      get: async (id) => {
        if (options.getWindowThrows) {
          throw new Error(options.getWindowThrows);
        }
        // windows.get succeeds: the window exists.
        return { id, state: 'minimized' };
      },
      remove: async (id) => {
        windowsRemoved.push(id);
        if (options.removeRejects) {
          throw new Error('Cannot remove window: backend failure');
        }
        return { id };
      },
    },
    tabs: {
      get: async (id) => ({ id, url: 'https://gemini.google.com/app' }),
      sendMessage: async () => ({ ok: true }),
    },
  };

  // chrome and YDGemini are defined BEFORE vm.runInNewContext is called.
  const sandbox = {
    chrome,
    YDGemini: { registerManagedTab: async () => {}, unregisterManagedTab: async () => {} },
    URL,
    Date,
    setTimeout,
    clearTimeout,
    Promise,
  };

  return {
    sandbox,
    storage,
    removedKeys,
    alarmsCreated,
    alarmsCleared,
    windowsRemoved,
    listeners,
  };
}

// Bounded polling: the startup sweep is asynchronous, so wait for the sweep
// to settle (bounded), then return.
async function waitForSweepSettled(env, maxMs) {
  const t0 = Date.now();
  while (Date.now() - t0 < maxMs) {
    // Give the sweep microtasks/macrotasks to run.
    await new Promise((resolve) => setTimeout(resolve, 10));
    // Sweep is settled once it has made its decision: the popup record is
    // either removed, or an alarm was created/cleared, or windows.remove
    // happened. Detect "no further progress" by checking that at least one
    // observable sweep effect exists and storage/alarm state is stable.
    const progress =
      env.removedKeys.length > 0 ||
      env.alarmsCreated.length > 0 ||
      env.alarmsCleared.length > 0 ||
      env.windowsRemoved.length > 0;
    if (progress) {
      // One extra quiet tick to ensure the sweep fully finished.
      const before = {
        r: env.removedKeys.length,
        c: env.alarmsCreated.length,
        cl: env.alarmsCleared.length,
        w: env.windowsRemoved.length,
      };
      await new Promise((resolve) => setTimeout(resolve, 20));
      const after = {
        r: env.removedKeys.length,
        c: env.alarmsCreated.length,
        cl: env.alarmsCleared.length,
        w: env.windowsRemoved.length,
      };
      if (before.r === after.r && before.c === after.c &&
          before.cl === after.cl && before.w === after.w) {
        return;
      }
    }
  }
  throw new Error('sweep did not settle within bounded polling window');
}

async function runCase(name, options, assertions) {
  const env = makeEnv(options);
  const ctx = vm.createContext(env.sandbox);

  // Evaluate source: the alarm listener must be registered synchronously.
  vm.runInNewContext(SRC, ctx);

  // Synchronous listener registration check.
  assert.equal(env.listeners.length, 1, `${name}: exactly one alarm listener registered synchronously`);
  assert.equal(typeof env.listeners[0], 'function', `${name}: listener is a function`);

  await waitForSweepSettled(env, 2000);

  console.log(`[${name}] removedKeys=${JSON.stringify(env.removedKeys)} ` +
    `alarmsCreated=${JSON.stringify(env.alarmsCreated)} ` +
    `alarmsCleared=${JSON.stringify(env.alarmsCleared)} ` +
    `windowsRemoved=${JSON.stringify(env.windowsRemoved)} ` +
    `popupRecordPresent=${POPUP_KEY in env.storage}`);

  await assertions(env);
  console.log(`[${name}] PASS`);
}

(async () => {
  // Case 1: windows.get throws a non-missing-window failure.
  await runCase('case1', { getWindowThrows: 'temporary backend failure' }, (env) => {
    // Record retained.
    assert.ok(POPUP_KEY in env.storage, 'case1: popup record retained');
    // No window removal.
    assert.equal(env.windowsRemoved.length, 0, 'case1: no windows.remove');
    // Alarm re-created for the popup window, when later than now.
    assert.equal(env.alarmsCreated.length, 1, 'case1: exactly one alarm created');
    assert.equal(env.alarmsCreated[0].name, POPUP_ALARM, 'case1: alarm name is yd:gemini-popup:42');
    assert.ok(typeof env.alarmsCreated[0].when === 'number', 'case1: alarm has numeric when');
    assert.ok(env.alarmsCreated[0].when > Date.now(), 'case1: alarm when is later than now');
    // No alarm cleared, record not removed.
    assert.equal(env.alarmsCleared.length, 0, 'case1: no alarm cleared');
    assert.ok(!env.removedKeys.includes(POPUP_KEY), 'case1: popup record not removed');
    // Unrelated record untouched.
    assert.ok(UNRELATED_KEY in env.storage, 'case1: unrelated record remains');
    assert.ok(!env.removedKeys.includes(UNRELATED_KEY), 'case1: unrelated record not removed');
  });

  // Case 2: windows.get succeeds, windows.remove rejects.
  await runCase('case2', { removeRejects: true }, (env) => {
    // Record retained.
    assert.ok(POPUP_KEY in env.storage, 'case2: popup record retained');
    // windows.remove was attempted on 42 (and rejected).
    assert.deepEqual(env.windowsRemoved, [42], 'case2: windows.remove attempted on 42');
    // Same alarm re-created.
    assert.equal(env.alarmsCreated.length, 1, 'case2: exactly one alarm created');
    assert.equal(env.alarmsCreated[0].name, POPUP_ALARM, 'case2: alarm name is yd:gemini-popup:42');
    assert.ok(env.alarmsCreated[0].when > Date.now(), 'case2: alarm when is later than now');
    // No alarm cleared, popup record not removed.
    assert.equal(env.alarmsCleared.length, 0, 'case2: no alarm cleared');
    assert.ok(!env.removedKeys.includes(POPUP_KEY), 'case2: popup record not removed');
    // Unrelated record untouched.
    assert.ok(UNRELATED_KEY in env.storage, 'case2: unrelated record remains');
    assert.ok(!env.removedKeys.includes(UNRELATED_KEY), 'case2: unrelated record not removed');
  });

  // Case 3: windows.get succeeds, windows.remove succeeds.
  await runCase('case3', {}, (env) => {
    // Exactly window 42 removed.
    assert.deepEqual(env.windowsRemoved, [42], 'case3: exactly window 42 removed');
    // Record removed.
    assert.ok(!(POPUP_KEY in env.storage), 'case3: popup record removed');
    assert.ok(env.removedKeys.includes(POPUP_KEY), 'case3: storage.remove called for popup key');
    // Alarm cleared.
    assert.deepEqual(env.alarmsCleared, [POPUP_ALARM], 'case3: popup alarm cleared');
    // No alarm created (window gone cleanly).
    assert.equal(env.alarmsCreated.length, 0, 'case3: no alarm created');
    // Unrelated record untouched.
    assert.ok(UNRELATED_KEY in env.storage, 'case3: unrelated record remains');
    assert.ok(!env.removedKeys.includes(UNRELATED_KEY), 'case3: unrelated record not removed');
  });

  // Case 4: windows.get throws the confirmed missing-window wording.
  await runCase('case4', { getWindowThrows: 'No window with id: 42' }, (env) => {
    // Record removed.
    assert.ok(!(POPUP_KEY in env.storage), 'case4: popup record removed');
    assert.ok(env.removedKeys.includes(POPUP_KEY), 'case4: storage.remove called for popup key');
    // Alarm cleared.
    assert.deepEqual(env.alarmsCleared, [POPUP_ALARM], 'case4: popup alarm cleared');
    // No windows.remove call (window confirmed missing).
    assert.equal(env.windowsRemoved.length, 0, 'case4: no windows.remove');
    // No alarm created.
    assert.equal(env.alarmsCreated.length, 0, 'case4: no alarm created');
    // Unrelated record untouched.
    assert.ok(UNRELATED_KEY in env.storage, 'case4: unrelated record remains');
    assert.ok(!env.removedKeys.includes(UNRELATED_KEY), 'case4: unrelated record not removed');
  });

  console.log('ALL CASES PASS');
})().catch((err) => {
  console.error('FAIL:', err && err.stack ? err.stack : err);
  process.exit(1);
});
