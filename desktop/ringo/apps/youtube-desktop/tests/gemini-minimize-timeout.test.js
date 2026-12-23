const fs = require('fs');
const src = fs.readFileSync(require('path').join(__dirname, '../extension/gemini-popup.js'), 'utf8');

const created = { t: 0 };
let updateCount = 0;
let windowState = 'normal';
let windowExists = true;
let dispatches = 0;

const chrome = {
  storage: { session: { get: async () => ({}), set: async () => {}, remove: async () => {} } },
  alarms: { onAlarm: { addListener: () => {} }, create: async () => {}, clear: async () => {} },
  windows: {
    create: async () => { created.t = Date.now(); return { id: 42, tabs: [{ id: 7 }] }; },
    update: async (id, opts) => { updateCount++; /* never minimizes */ return { id, state: windowState }; },
    get: async (id) => { if (!windowExists) throw new Error('gone'); return { id, state: windowState }; },
    remove: async (id) => { windowExists = false; return { id }; },
  },
  tabs: {
    get: async (id) => ({ id, url: 'https://gemini.google.com/app' }),
    sendMessage: async (tabId, msg) => {
      if (msg.type === 'yd:gemini-ping') return { ok: true };
      dispatches++;
      return { requestId: msg.requestId, videoId: msg.videoId, status: 'ok', text: 'x' };
    },
  },
};
globalThis.chrome = chrome;
globalThis.YDGemini = { registerManagedTab: async () => {}, unregisterManagedTab: async () => {} };

eval(src);

const req = { requestId: 'r1', videoId: 'aaaaaaaaAAA', title: 't',
  prompt: 'summarize https://www.youtube.com/watch?v=aaaaaaaaAAA' };

(async () => {
  const t0 = Date.now();
  const res = await globalThis.YDGeminiFrame.run(req, 1000);
  const dt = Date.now() - t0;
  console.log('result:', JSON.stringify(res));
  console.log('updateCount:', updateCount, 'dispatches:', dispatches, 'elapsed:', dt, 'windowExists:', windowExists);
  const ok = res.status === 'error' && res.message === 'overall timeout' && dispatches === 0 && !windowExists;
  console.log(ok ? 'PASS: never minimized -> timeout, popup closed, no dispatch' : 'FAIL');
  process.exit(ok ? 0 : 1);
})();
