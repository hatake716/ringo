(function() {
  const ALLOWED = ['JP','US','GB','KR','TW','DE','FR','IN','BR','CA','AU'];
  const BASE = 'https://charts.youtube.com';

  function isNormalHome(url) {
    try {
      const u = new URL(url);
      if (u.origin !== BASE) return false;
      if (u.search || u.hash) return false;
      const p = u.pathname;
      if (p === '/') return true;
      const m = p.match(/^\/([A-Za-z]{2})\/?$/);
      if (!m) return false;
      return ALLOWED.includes(m[1].toUpperCase());
    } catch { return false; }
  }

  function chromeGet(id) {
    return new Promise((res, rej) => {
      chrome.tabs.get(id, t => {
        const e = chrome.runtime.lastError;
        if (e) rej(new Error(e.message));
        else res(t);
      });
    });
  }

  function chromeCreate(url) {
    return new Promise((resolve, reject) => {
      chrome.windows.create({ url, type: 'popup', state: 'minimized', focused: false }, w => {
        if (chrome.runtime.lastError) {
          reject(new Error(chrome.runtime.lastError.message));
          return;
        }
        setTimeout(() => {
          chrome.windows.update(w.id, { state: 'minimized', focused: false }, updated => {
            if (chrome.runtime.lastError) {
              reject(new Error(chrome.runtime.lastError.message));
              return;
            }
            resolve(w);
          });
        }, 700);
      });
    });
  }

  function chromeGetWindow(id) {
    return new Promise((res, rej) => {
      chrome.windows.get(id, { populate: true }, w => {
        const e = chrome.runtime.lastError;
        if (e) rej(new Error(e.message));
        else res(w);
      });
    });
  }

  function chromeRemove(id) {
    return new Promise(res => {
      chrome.windows.remove(id, () => {
        chrome.runtime.lastError;
        res();
      });
    });
  }

  function chromeSend(id, msg, timeoutMs) {
    return new Promise((res, rej) => {
      let settled = false;
      const timer = setTimeout(() => {
        if (!settled) {
          settled = true;
          rej(new Error('timeout'));
        }
      }, timeoutMs);
      chrome.tabs.sendMessage(id, msg, resp => {
        const e = chrome.runtime.lastError;
        if (settled) return;
        settled = true;
        clearTimeout(timer);
        if (e) rej(new Error(e.message));
        else if (!resp) rej(new Error('no response'));
        else res(resp);
      });
    });
  }

  async function request(body) {
    if (!body || typeof body !== 'object' || Array.isArray(body) || body.browseId !== 'FEmusic_analytics_charts_home') {
      throw new Error('Invalid body');
    }
    const createdWindow = await chromeCreate(BASE + '/JP');
    const windowId = createdWindow.id;
    const id = createdWindow.tabs[0].id;
    let ownedUrl = BASE + '/JP';
    let ready = false;
    const deadline = Date.now() + 25000;
    try {
      while (Date.now() < deadline) {
        const tab = await chromeGet(id);
        if (tab.status === 'complete') {
          if (!isNormalHome(tab.url)) {
            throw new Error('Chartsページが変更されました');
          }
          ownedUrl = tab.url;
          const timeoutMillis = Math.max(1, Math.min(1000, deadline - Date.now()));
          try {
            const resp = await chromeSend(id, { type: 'yd:charts-ready' }, timeoutMillis);
            if (resp.ok === true) {
              ready = true;
              break;
            }
          } catch (e) {
            /* content registration may not be ready yet; bounded outer deadline */
          }
        }
        await new Promise(r => setTimeout(r, 250));
      }
      if (!ready) {
        throw new Error('Ready timeout');
      }
      await new Promise((resolve, reject) => {
        chrome.windows.update(windowId, { state: 'minimized', focused: false }, () => {
          if (chrome.runtime.lastError) {
            reject(new Error(chrome.runtime.lastError.message));
          } else {
            resolve();
          }
        });
      });
      await new Promise(resolve => setTimeout(resolve, 100));
      const mapped = await chromeGetWindow(windowId);
      if (mapped.state !== 'minimized' || mapped.focused !== false) {
        throw new Error('Japanese error: window not minimized/mapped correctly');
      }
      const fetchResp = await chromeSend(id, { type: 'yd:charts-fetch', body }, 30000);
      if (fetchResp.ok !== true || typeof fetchResp.data !== 'object' || fetchResp.data === null) {
        const err = new Error(fetchResp.message || 'Charts取得エラー');
        err.status = fetchResp.status || 0;
        throw err;
      }
      return fetchResp.data;
    } finally {
      try {
        const currentWindow = await chromeGetWindow(windowId);
        const current = currentWindow.tabs?.find(t => t.id === id);
        if (currentWindow.state === 'minimized' && currentWindow.focused === false && currentWindow.tabs.length === 1 && current && current.url === ownedUrl && isNormalHome(current.url)) {
          await chromeRemove(windowId);
        }
      } catch (e) {
        // ignore
      }
    }
  }
  globalThis.YDCharts = { request };
})();
