const fs = require('fs');
const src = fs.readFileSync(require('path').join(__dirname, '../extension/gemini-popup.js'), 'utf8');
const created = { t: 0 };
let updateCount = 0;
let windowExists = true;
let dispatches = 0;
const chrome = {
  storage: { session: { get: async () => ({}), set: async () => {}, remove: async () => {} } },
  alarms: { onAlarm: { addListener: () => {} }, create: async () => {}, clear: async () => {} },
  windows: {
    create: async () => { created.t = Date.now(); return { id: 42, tabs: [{ id: 7 }] }; },
    update: async (id) => { updateCount++; return { id, state: 'normal' }; },
    get: async (id) => {
      if (updateCount >= 2) throw new Error('No window with ID ' + id); // windows.get fails after 2nd update
      return { id, state: 'normal' };
    },
    remove: async (id) => { windowExists = false; return { id }; },
  },
  tabs: {
    get: async (id) => ({ id, url: 'https://gemini.google.com/app' }),
    sendMessage: async (t, m) => { if (m.type === 'yd:gemini-ping') return { ok: true }; dispatches++; return { requestId: m.requestId, videoId: m.videoId, status: 'ok', text: 'x' }; },
  },
};
globalThis.chrome = chrome;
globalThis.YDGemini = { registerManagedTab: async () => {}, unregisterManagedTab: async () => {} };
eval(src);
const req = { requestId: 'r1', videoId: 'aaaaaaaaAAA', title: 't',
  prompt: 'summarize https://www.youtube.com/watch?v=aaaaaaaaAAA' };
(async () => {
  const res = await globalThis.YDGeminiFrame.run(req, 5000);
  console.log('result:', JSON.stringify(res));
  console.log('updateCount:', updateCount, 'dispatches:', dispatches, 'windowExists:', windowExists);
  const ok = res.status === 'error' && res.message === 'popup minimize failed' && dispatches === 0 && !windowExists;
  console.log(ok ? 'PASS: windows.get failure fatal -> popup closed, no dispatch' : 'FAIL');
  process.exit(ok ? 0 : 1);
})();
