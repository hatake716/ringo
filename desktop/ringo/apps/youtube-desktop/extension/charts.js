(() => {
  const CHALLENGE = ['automated queries', 'unusual traffic'];
  const COUNTRIES = new Set(['JP', 'US', 'GB', 'KR', 'TW', 'DE', 'FR', 'IN', 'BR', 'CA', 'AU']);
  const TYPES = new Set(['VIDEOS', 'TRENDING_VIDEOS', 'TRENDING_MOVIES']);
  const PERIODS = new Set(['DAILY', 'WEEKLY']);
  const BROWSE_ID = 'FEmusic_analytics_charts_home';
  const MAX_BYTES = 8 * 1024 * 1024;
  let busy = false;

  chrome.runtime.onMessage.addListener((msg, sender, sendResponse) => {
    if (sender.id !== chrome.runtime.id || sender.tab !== undefined) return false;
    if (window.top !== window) return false;
    if (location.origin !== 'https://charts.youtube.com') return false;

    if (!msg || typeof msg !== 'object' || Array.isArray(msg)) return false;

    if (msg.type === 'yd:charts-ready') {
      sendResponse({ ok: true });
      return false;
    }

    if (msg.type === 'yd:charts-fetch') {
      if (busy) {
        sendResponse({ ok: false, status: 0, message: '取得処理が実行中です。' });
        return false;
      }
      busy = true;
      handleFetch(msg.body).then(r => {
        try { sendResponse(r); } catch (e) {}
      }).catch(() => {
        try { sendResponse({ ok: false, status: 0, message: '取得中にエラーが発生しました。' }); } catch (e) {}
      }).finally(() => { busy = false; });
      return true;
    }

    return false;
  });

  function normalize(body) {
    if (!body || typeof body !== 'object' || Array.isArray(body)) return null;
    if (body.browseId !== BROWSE_ID) return null;
    if (typeof body.query !== 'string') return null;

    const params = new URLSearchParams(body.query);
    const perspective = params.get('perspective');
    const country = params.get('chart_params_country_code');
    const type = params.get('chart_params_chart_type');
    const period = params.get('chart_params_period_type');

    if (perspective !== 'CHART_DETAILS') return null;
    if (!COUNTRIES.has(country)) return null;
    if (!TYPES.has(type)) return null;

    let finalPeriod = period;
    if (!finalPeriod) {
      finalPeriod = 'DAILY';
    }
    if (!PERIODS.has(finalPeriod)) return null;

    if (type === 'VIDEOS') {
      finalPeriod = 'DAILY';
    }

    const out = new URLSearchParams();
    out.set('perspective', 'CHART_DETAILS');
    out.set('chart_params_country_code', country);
    out.set('chart_params_chart_type', type);
    out.set('chart_params_period_type', finalPeriod);

    return {
      context: { client: { clientName: 'WEB_MUSIC_ANALYTICS', clientVersion: '2.0', hl: 'en', gl: country } },
      browseId: BROWSE_ID,
      query: out.toString()
    };
  }

  function detectChallenge() {
    const t = document.title.toLowerCase();
    const b = document.body ? document.body.innerText.toLowerCase() : '';
    if (t.includes('sorry')) return true;
    for (const s of CHALLENGE) {
      if (b.includes(s)) return true;
    }
    return false;
  }

  async function handleFetch(body) {
    try {
      const normalized = normalize(body);
      if (!normalized) return { ok: false, status: 0, message: 'パラメータが不正です。' };

      if (detectChallenge()) {
        return { ok: false, status: 403, message: 'YouTube Charts公式ページで確認が必要です。自動再試行は行いません。' };
      }

      const ctrl = new AbortController();
      const timer = setTimeout(() => ctrl.abort(), 20000);

      try {
        const resp = await fetch('/youtubei/v1/browse?alt=json', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json', 'X-Youtube-Client-Name': '79', 'X-Youtube-Client-Version': '2.0' },
          body: JSON.stringify(normalized),
          signal: ctrl.signal
        });

        if (resp.status !== 200) {
          return { ok: false, status: resp.status, message: 'YouTube Charts公式ページから取得できませんでした。公式ページで状態を確認してください。' };
        }

        let data;
        if (resp.body && typeof resp.body.getReader === 'function') {
          const reader = resp.body.getReader();
          const chunks = [];
          let total = 0;
          while (true) {
            const { done, value } = await reader.read();
            if (done) break;
            total += value.length;
            if (total > MAX_BYTES) {
              await reader.cancel().catch(() => {});
              ctrl.abort();
              return { ok: false, status: 0, message: '応答サイズ上限超過。' };
            }
            chunks.push(value);
          }
          const merged = new Uint8Array(total);
          let off = 0;
          for (const c of chunks) { merged.set(c, off); off += c.length; }
          data = JSON.parse(new TextDecoder().decode(merged));
        } else {
          const text = await resp.text();
          const bytes = new TextEncoder().encode(text).length;
          if (bytes > MAX_BYTES) return { ok: false, status: 0, message: '応答サイズ上限超過。' };
          data = JSON.parse(text);
        }

        return { ok: true, data };
      } finally {
        clearTimeout(timer);
      }
    } catch (e) {
      return { ok: false, status: 0, message: '取得中にエラーが発生しました。' };
    }
  }
})();
