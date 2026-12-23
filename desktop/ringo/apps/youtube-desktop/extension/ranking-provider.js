// ranking-provider.js - Standalone service worker module for YouTube regional rankings
globalThis.YDRanking = (() => {
  const REGIONS = ['JP','US','GB','KR','TW','DE','FR','IN','BR','CA','AU'];
  const CATEGORIES = ['music','gaming','movies','all'];
  const CACHE_TTL_MS = 5 * 60 * 1000;
  const BASELINE_MIN_MS = 5 * 60 * 1000;
  const BASELINE_MAX_MS = 24 * 60 * 60 * 1000;

  function validateRegion(r) { if (!REGIONS.includes(r)) throw new Error('地域が不正です'); return r; }
  function validateCategory(c) { if (!CATEGORIES.includes(c)) throw new Error('カテゴリが不正です'); return c; }

  async function getSettings() {
    const data = await chrome.storage.local.get('settings');
    return data.settings || {};
  }

  async function setSettings(settings) {
    await chrome.storage.local.set({ settings });
  }

  function cacheKey(region, category) { return `rank:${region}:${category}`; }

  async function getCache(key) {
    const data = await chrome.storage.local.get(key);
    return data[key] || null;
  }

  async function setCache(key, value) {
    await chrome.storage.local.set({ [key]: value });
  }

  function parseBalancedJSON(text) {
    let depth = 0, inStr = false, esc = false;
    for (let i = 0; i < text.length; i++) {
      const c = text[i];
      if (esc) { esc = false; continue; }
      if (c === '\\') { esc = true; continue; }
      if (inStr) { if (c === '"') inStr = false; continue; }
      if (c === '"') { inStr = true; continue; }
      if (c === '{' || c === '[') depth++;
      if (c === '}' || c === ']') depth--;
    }
    return JSON.parse(text);
  }

  function extractYtInitialData(html) {
    const markers = ['var ytInitialData = ', 'ytInitialData = '];
    let idx = -1;
    for (const m of markers) {
      const i = html.indexOf(m);
      if (i >= 0) { idx = i; break; }
    }
    if (idx < 0) throw new Error('ytInitialDataが見つかりません');
    const marker = markers.find(m => html.indexOf(m) === idx);
    const start = idx + marker.length;
    let depth = 0, inStr = false, esc = false, end = -1;
    for (let i = start; i < html.length; i++) {
      const c = html[i];
      if (esc) { esc = false; continue; }
      if (c === '\\') { esc = true; continue; }
      if (inStr) { if (c === '"') inStr = false; continue; }
      if (c === '"') { inStr = true; continue; }
      if (c === '{' || c === '[') depth++;
      if (c === '}' || c === ']') { depth--; if (depth === 0) { end = i + 1; break; } }
    }
    if (end < 0) throw new Error('JSON解析失敗');
    return parseBalancedJSON(html.slice(start, end));
  }

  function walkGridVideo(node, results) {
    if (!node || typeof node !== 'object') return;
    if (node.gridVideoRenderer) {
      const r = node.gridVideoRenderer;
      const vid = r.videoId;
      const title = r.title?.runs?.map(r=>r.text).join('') || '';
      const channel = r.shortBylineText?.runs?.[0]?.text || '';
      const thumb = r.thumbnail?.thumbnails?.slice(-1)[0]?.url || '';
      const vcText = r.viewCountText?.simpleText || r.viewCountText?.runs?.map(r=>r.text).join('') || '';
      results.push({ videoId: vid, title, channel, thumbnail: thumb, viewCountStr: vcText });
    }
    for (const key of Object.keys(node)) {
      const child = node[key];
      if (Array.isArray(child)) child.forEach(c => walkGridVideo(c, results));
      else if (child && typeof child === 'object') walkGridVideo(child, results);
    }
  }

  function parseViewCount(str) {
    const m = str.match(/^([0-9][0-9,]*) views?$/);
    return m ? parseInt(m[1].replace(/,/g, ''), 10) : null;
  }

  function validateImageUrl(url) {
    if (!url) return '';
    try {
      const u = new URL(url);
      if (u.protocol !== 'https:') return '';
      const host = u.hostname;
      if (host === 'i.ytimg.com' || host.endsWith('.ytimg.com') || host.endsWith('.googleusercontent.com')) return url;
      return '';
    } catch { return ''; }
  }

  async function fetchText(url, options = {}) {
    const controller = new AbortController();
    const timeout = setTimeout(() => controller.abort(), 20000);
    try {
      const res = await fetch(url, { ...options, signal: controller.signal });
      clearTimeout(timeout);
      if (!res.ok) throw new Error('取得失敗');
      const text = await res.text();
      if (text.length > 8 * 1024 * 1024) throw new Error('応答サイズ超過');
      return text;
    } catch (e) { clearTimeout(timeout); throw e; }
  }

  async function fetchJson(url, options = {}) {
    if (url === 'https://charts.youtube.com/youtubei/v1/browse?alt=json') {
      if (!globalThis.YDCharts) {
        throw new Error('ブリッジが見つかりません');
      }
      return globalThis.YDCharts.request(JSON.parse(options.body));
    }
    const text = await fetchText(url, options);
    return JSON.parse(text);
  }

  async function fetchGaming(region) {
    const url = `https://www.youtube.com/gaming/trending?gl=${region}&hl=en`;
    const text = await fetchText(url);
    const data = extractYtInitialData(text);
    const results = [];
    walkGridVideo(data, results);
    const seen = new Set();
    const validResults = [];
    for (const r of results) {
      if (!r.videoId || !/^[A-Za-z0-9_-]{11}$/.test(r.videoId)) continue;
      if (seen.has(r.videoId)) continue;
      seen.add(r.videoId);
      const vc = parseViewCount(r.viewCountStr);
      validResults.push({ videoId: r.videoId, title: r.title, channel: r.channel, thumbnail: validateImageUrl(r.thumbnail), viewCount: vc });
    }
    return validResults;
  }

  async function fetchMusic(region) {
    const body = { context: { client: { clientName: 'WEB_MUSIC_ANALYTICS', clientVersion: '2.0', hl: 'en', gl: region } }, browseId: 'FEmusic_analytics_charts_home', query: `perspective=CHART_DETAILS&chart_params_country_code=${region}&chart_params_chart_type=VIDEOS&chart_params_period_type=DAILY` };
    const data = await fetchJson('https://charts.youtube.com/youtubei/v1/browse?alt=json', { method: 'POST', headers: { 'Content-Type': 'application/json', 'X-Youtube-Client-Name': '79', 'X-Youtube-Client-Version': '2.0' }, body: JSON.stringify(body) });
    let section = null;
    function findMusicSection(node) {
      if (node.musicAnalyticsSectionRenderer) return node.musicAnalyticsSectionRenderer;
      for (const k of Object.keys(node)) { const c = node[k]; if (c && typeof c === 'object') { const r = findMusicSection(c); if (r) return r; } }
      return null;
    }
    section = findMusicSection(data.contents?.sectionListRenderer?.contents?.[0] || data);
    if (!section) throw new Error('チャートデータが見つかりません');
    const videos = section.content?.videos || [];
    let chartData = null, periodEnd = null, isDaily = true;
    for (const v of videos) {
      if (v.listType === 'TOP_VIEWS_CHART') { chartData = v.videoViews; periodEnd = v.endDate; break; }
    }
    if (!chartData) {
      for (const v of videos) {
        if (v.listType === 'TRENDING_CHART') { chartData = v.videoViews; periodEnd = v.endDate; isDaily = false; break; }
      }
    }
    if (!chartData) {
      // Fallback to TRENDING_VIDEOS request
      const fallbackBody = { context: { client: { clientName: 'WEB_MUSIC_ANALYTICS', clientVersion: '2.0', hl: 'en', gl: region } }, browseId: 'FEmusic_analytics_charts_home', query: `perspective=CHART_DETAILS&chart_params_country_code=${region}&chart_params_chart_type=TRENDING_VIDEOS&chart_params_period_type=DAILY` };
      const fallbackData = await fetchJson('https://charts.youtube.com/youtubei/v1/browse?alt=json', { method: 'POST', headers: { 'Content-Type': 'application/json', 'X-Youtube-Client-Name': '79', 'X-Youtube-Client-Version': '2.0' }, body: JSON.stringify(fallbackBody) });
      let fSection = null;
      function findMusicSectionF(node) {
        if (node.musicAnalyticsSectionRenderer) return node.musicAnalyticsSectionRenderer;
        for (const k of Object.keys(node)) { const c = node[k]; if (c && typeof c === 'object') { const r = findMusicSectionF(c); if (r) return r; } }
        return null;
      }
      fSection = findMusicSectionF(fallbackData.contents?.sectionListRenderer?.contents?.[0] || fallbackData);
      if (!fSection) throw new Error('チャートデータが見つかりません');
      const fVideos = fSection.content?.videos || [];
      for (const v of fVideos) {
        if (v.listType === 'TRENDING_CHART') { chartData = v.videoViews; periodEnd = v.endDate; isDaily = false; break; }
      }
      if (!chartData) throw new Error('チャートデータが見つかりません');
    }

    if (!chartData || chartData.length === 0) throw new Error('チャートデータが見つかりません');

    const items = [];
    for (const entry of chartData || []) {
      const rawVc = entry.viewCount;
      const rawGp = entry.chartEntryMetadata?.percentViewsChange;
      const vc = (rawVc !== null && rawVc !== undefined && rawVc !== '' && Number.isFinite(Number(rawVc))) ? Number(rawVc) : null;
      const gp = (rawGp !== null && rawGp !== undefined && rawGp !== '' && Number.isFinite(Number(rawGp))) ? Number(rawGp) : null;
      items.push({ videoId: entry.id, title: entry.title, channel: entry.channelName, thumbnail: validateImageUrl(entry.thumbnail?.thumbnails?.slice(-1)[0]?.url), viewCount: vc, growthPercent: gp, chartRank: entry.chartEntryMetadata?.currentPosition, periodViews: vc });
    }

    const valid = items.filter(i => i.growthPercent !== null).sort((a,b) => b.growthPercent - a.growthPercent);
    const unavailable = items.filter(i => i.growthPercent === null);
    const sorted = isDaily ? valid.concat(unavailable) : items;

    const mode = isDaily ? 'regional-growth' : 'official';
    const notice = isDaily ? '選択地域の音楽チャート掲載動画を前日比の高い順で表示。全動画の網羅ではありません。' : '選択地域の音楽チャート掲載動画。公式順位順。';

    return { items: sorted.map((i, idx) => ({ videoId: i.videoId, title: i.title, channel: i.channel, thumbnail: i.thumbnail, viewCount: i.viewCount, growthPercent: i.growthPercent, periodViews: i.periodViews, rank: idx + 1 })), mode, periodEnd, source: 'YouTube Charts 日次音楽チャート', notice };
  }

  async function fetchMovies(region) {
    const body = { context: { client: { clientName: 'WEB_MUSIC_ANALYTICS', clientVersion: '2.0', hl: 'en', gl: region } }, browseId: 'FEmusic_analytics_charts_home', query: `perspective=CHART_DETAILS&chart_params_country_code=${region}&chart_params_chart_type=TRENDING_MOVIES&chart_params_period_type=DAILY` };
    const data = await fetchJson('https://charts.youtube.com/youtubei/v1/browse?alt=json', { method: 'POST', headers: { 'Content-Type': 'application/json', 'X-Youtube-Client-Name': '79', 'X-Youtube-Client-Version': '2.0' }, body: JSON.stringify(body) });
    let section = null;
    function findMusicSection(node) {
      if (node.musicAnalyticsSectionRenderer) return node.musicAnalyticsSectionRenderer;
      for (const k of Object.keys(node)) { const c = node[k]; if (c && typeof c === 'object') { const r = findMusicSection(c); if (r) return r; } }
      return null;
    }
    section = findMusicSection(data.contents?.sectionListRenderer?.contents?.[0] || data);
    if (!section) throw new Error('チャートデータが見つかりません');
    const videos = section.content?.videos || [];
    let chartData = null, periodEnd = null;
    for (const v of videos) { if (v.listType === 'TRENDING_MOVIES_CHART') { chartData = v.videoViews; periodEnd = v.endDate; break; } }
    if (!chartData) throw new Error('チャートデータが見つかりません');

    const items = [];
    for (const entry of chartData || []) {
      const rawVc = entry.viewCount;
      const vc = (rawVc !== null && rawVc !== undefined && rawVc !== '' && Number.isFinite(Number(rawVc))) ? Number(rawVc) : null;
      items.push({ videoId: entry.id, title: entry.title, channel: entry.channelName, thumbnail: validateImageUrl(entry.thumbnail?.thumbnails?.slice(-1)[0]?.url), viewCount: vc });
    }
    return { items: items.map((i, idx) => ({ ...i, rank: idx + 1 })), mode: 'official', periodEnd, source: 'YouTube映画の急上昇', notice: '選択地域の映画チャート掲載動画。公式順位順。' };
  }

  async function fetchAll(region, apiKey) {
    if (!apiKey) throw new Error('allカテゴリにはYouTube Data APIキーが必要です。設定で入力してください。');
    const params = new URLSearchParams({ part: 'snippet,statistics', chart: 'mostPopular', maxResults: '50', regionCode: region, key: apiKey });
    const url = `https://www.googleapis.com/youtube/v3/videos?${params.toString()}`;
    const data = await fetchJson(url);
    const items = (data.items || []).map((v, idx) => ({ videoId: v.id, title: v.snippet.title, channel: v.snippet.channelTitle, thumbnail: validateImageUrl(v.snippet.thumbnails?.high?.url), viewCount: Number(v.statistics.viewCount) || null, rank: idx + 1 }));
    return { items, mode: 'official', periodEnd: null, source: 'YouTube Data API mostPopular', notice: '選択地域の公式急上昇リスト。viewCountは全世界合計です。' };
  }

  const inFlight = new Map();

  async function get(region, category = 'music') {
    region = validateRegion(region);
    category = validateCategory(category);
    const key = cacheKey(region, category);

    if (inFlight.has(key)) return inFlight.get(key);

    const promise = (async () => {
      const cached = await getCache(key);
      if (cached && Date.now() - cached.sampledAt < CACHE_TTL_MS) return cached;

      let result;
      try {
        if (category === 'music') result = await fetchMusic(region);
        else if (category === 'movies') result = await fetchMovies(region);
        else if (category === 'gaming') { const raw = await fetchGaming(region); result = { items: raw.map((r, i) => ({ ...r, rank: i + 1 })), mode: 'warming', periodEnd: null, source: 'YouTube ゲームの急上昇', notice: '選択地域のゲーム候補リスト。全世界viewCountです。' }; }
        else if (category === 'all') { const settings = await getSettings(); result = await fetchAll(region, settings.youtubeApiKey); }
      } catch (e) {
        if (cached) {
          return { ...cached, notice: '取得に失敗したため前回取得データを表示しています', stale: true };
        }
        throw new Error(`ランキング取得失敗: ${e.message}`);
      }

      let baselineAt=null;
      // Baseline logic for gaming velocity
      if (category === 'gaming') {
        const baselineKey = `baseline:${region}:gaming`;
        const baseline = await getCache(baselineKey);
        const now = Date.now();
        let mode = 'warming';
        let items = result.items;

        if (baseline && baseline.sampledAt) {
          const elapsed = now - baseline.sampledAt;
          if (elapsed >= BASELINE_MIN_MS && elapsed <= BASELINE_MAX_MS) {
            const prevMap = new Map(baseline.items.map(i => [i.videoId, i.viewCount]));
            items = items.map(item => {
              const prev = prevMap.get(item.videoId);
              if (prev !== null && item.viewCount !== null && item.viewCount >= prev) {
                return { ...item, growthPerHour: Math.round((item.viewCount - prev) / (elapsed / 3600000)) };
              }
              return { ...item, growthPerHour: null };
            });
            const comparable = items.filter(i => i.growthPerHour !== null);
            if (comparable.length > 0) { mode = 'velocity'; baselineAt=baseline.sampledAt; items.sort((a, b) => { if (b.growthPerHour === null && a.growthPerHour === null) return 0; if (b.growthPerHour === null) return -1; if (a.growthPerHour === null) return 1; return b.growthPerHour - a.growthPerHour; }); }
          }
        }

        // Update baseline every >=5min
        if (!baseline || now - baseline.sampledAt >= BASELINE_MIN_MS) {
          await setCache(baselineKey, { sampledAt: now, items: result.items.map(i => ({ videoId: i.videoId, viewCount: i.viewCount })) });
        }

        items = items.map((i, idx) => ({ ...i, rank: idx + 1 }));
        result = { ...result, items, mode, notice: mode === 'velocity' ? '選択地域のゲーム候補の世界合計再生数の観測差分、地域内再生数ではない' : 'warming初回計測中5分以上の観測後' };
      }

      const out = { items: result.items, mode: result.mode, sampledAt: Date.now(), baselineAt, source: result.source, notice: result.notice, periodEnd: result.periodEnd };
      await setCache(key, out);
      return out;
    })();

    inFlight.set(key, promise);
    promise.then(() => inFlight.delete(key), () => inFlight.delete(key));
    return promise;
  }

  async function refresh() {
    const settings = await getSettings();
    const region = validateRegion(settings.region || 'JP');
    const category = validateCategory(settings.category || 'music');
    await get(region, category);
  }

  return { get, refresh, validateRegion, validateCategory, parseViewCount, extractYtInitialData, walkGridVideo };
})();
