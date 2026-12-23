(function() {
  const state = { id: null, startedAt: 0, selected: false, enabled: true };

  function getVideoId() {
    const url = new URL(location.href);
    if (url.pathname !== '/watch') return null;
    const v = url.searchParams.get('v');
    return /^[A-Za-z0-9_-]{11}$/.test(v) ? v : null;
  }

  function isLive(pr, vd) {
    const details = pr?.microformat?.playerMicroformatRenderer?.liveBroadcastDetails || {};
    return details.isLiveNow === true || (pr?.videoDetails?.isLive === true && !details.endTimestamp);
  }

  function isJapaneseAudioTrack(track) {
    if (!track || typeof track !== 'object') return false;
    const candidates = [track];
    for (const key in track) {
      const val = track[key];
      if (val && typeof val === 'object' && !Array.isArray(val)) {
        candidates.push(val);
      }
    }
    for (const c of candidates) {
      if (!c || typeof c !== 'object') continue;
      if (c !== track) {
        const hasId = typeof c.id === 'string';
        const hasAudioMeta = (typeof c.audioIsDefault === 'boolean') || (typeof c.isDefault === 'boolean' && typeof c.name === 'string');
        if (!hasId || !hasAudioMeta) continue;
        if ('url' in c) continue;
      }
      const langCode = String(c.languageCode || c.id || '').toLowerCase();
      if (langCode === 'ja' || /^ja[-_.]/.test(langCode)) return true;
      const dn = typeof c.displayName === 'string' ? c.displayName : (c.displayName && c.displayName.simpleText);
      if (dn === '日本語' || dn === 'Japanese') return true;
      if (typeof c.name === 'string' && (c.name === '日本語' || c.name.toLowerCase() === 'japanese')) return true;
    }
    return false;
  }

  function getAudioStatus() {
    if (!state.enabled) return '元の音声';
    if (state.selected) return '日本語音声を選択済み';
    const elapsed = Date.now() - state.startedAt;
    if (elapsed >= 25000) return '日本語音声なし';
    return '日本語音声を確認中';
  }

  function postMessage(videoId, title, live, audioStatus) {
    window.postMessage({ source: 'youtube-desktop-player', videoId, title, live, audioStatus }, location.origin);
  }

  function tick() {
    const id = getVideoId();
    if (!id) return;

    if (state.id !== id) {
      state.id = id;
      state.startedAt = Date.now();
      state.selected = false;
    }

    const player = document.getElementById('movie_player');
    if (!player || !player.getVideoData) return;

    let vd, pr;
    try {
      vd = player.getVideoData();
      pr = player.getPlayerResponse();
    } catch (e) {
      return;
    }

    if (!vd) return;
    if (vd.video_id !== id) return;

    const live = isLive(pr, vd);
    const title = vd.title || pr?.videoDetails?.title || '';

    // Audio selection logic
    if (state.enabled && !state.selected && (Date.now() - state.startedAt < 25000)) {
      try {
        const tracks = player.getAvailableAudioTracks();
        if (!tracks || tracks.length === 0) {
          // Empty, retry next tick
        } else {
          const jaTrack = tracks.find(isJapaneseAudioTrack);

          if (jaTrack) {
            try {
              player.setAudioTrack(jaTrack);
              const current = typeof player.getAudioTrack === 'function' ? player.getAudioTrack() : null;
              if (typeof player.getAudioTrack !== 'function' || isJapaneseAudioTrack(current)) {
                state.selected = true;
              }
            } catch (e) {
              // Setter threw, retry next tick
            }
          }
        }
      } catch (e) {
        // getAvailableAudioTracks threw, retry next tick
      }

      if (!state.selected && Date.now() - state.startedAt >= 25000) {
        // Timeout reached, stop trying
      }
    }

    const audioStatus = getAudioStatus();

    postMessage(id, title, live, audioStatus);
  }

  window.addEventListener('message', function(event) {
    if (event.source !== window || event.origin !== location.origin) return;
    const data = event.data;
    if (!data || data.source !== 'youtube-desktop-ui' || data.type !== 'audio-preference') return;

    const enabled = !!data.enabled;
    if (state.enabled === false && enabled === true) {
      state.enabled = true;
      state.selected = false;
      state.startedAt = Date.now();
    } else {
      state.enabled = enabled;
    }
  });

  window.addEventListener('yt-navigate-finish', tick);

  setInterval(tick, 1000);
})();
