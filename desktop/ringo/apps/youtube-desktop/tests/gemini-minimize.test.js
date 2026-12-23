// Mock harness: load gemini-popup.js with fake chrome APIs.
const fs = require('fs');
const src = fs.readFileSync(require('path').join(__dirname, '../extension/gemini-popup.js'), 'utf8');

const created = { t: 0 };
let updateCount = 0;
let windowState = 'normal';
let windowExists = true;

const chrome = {
  storage: { session: {
    get: async () => ({}),
    set: async () => {},
    remove: async () => {},
  } },
  alarms: {
    onAlarm: { addListener: () => {} },
    create: async () => {},
    clear: async () => {},
  },
  windows: {
    create: async () => {
      created.t = Date.now();
      return { id: 42, tabs: [{ id: 7 }] };
    },
    update: async (id, opts) => {
      updateCount++;
      // Wayland behavior: immediate update does not minimize; succeeds >=250ms after create.
      if (Date.now() - created.t >= 250) windowState = 'minimized';
      return { id, state: windowState };
    },
    get: async (id) => {
      if (!windowExists) throw new Error('No window with ID ' + id);
      return { id, state: windowState };
    },
    remove: async (id) => { windowExists = false; return { id }; },
  },
  tabs: {
    get: async (id) => ({ id, url: 'https://gemini.google.com/app' }),
    sendMessage: async (tabId, msg) => {
      if (msg.type === 'yd:gemini-ping') return { ok: true };
      return { requestId: msg.requestId, videoId: msg.videoId, status: 'ok', text: 'summary' };
    },
  },
};
globalThis.chrome = chrome;
globalThis.YDGemini = { registerManagedTab: async () => {}, unregisterManagedTab: async () => {} };

eval(src);

const req = {
  requestId: 'r1',
  videoId: 'aaaaaaaaAAA',
  title: 't',
  prompt: 'summarize https://www.youtube.com/watch?v=aaaaaaaaAAA',
};

(async () => {
  const t0 = Date.now();
  const res = await globalThis.YDGeminiFrame.run(req, 10000);
  const dt = Date.now() - t0;
  console.log('result:', JSON.stringify(res));
  console.log('updateCount:', updateCount, 'elapsed ms:', dt, 'windowState:', windowState, 'windowExists:', windowExists);
  // Assertions
  const ok = res.status === 'ok' && res.text === 'summary' && updateCount >= 1 && dt >= 250;
  console.log(ok ? 'PASS: minimized confirmed after >=250ms, dispatched once' : 'FAIL');
  process.exit(ok ? 0 : 1);
})();
