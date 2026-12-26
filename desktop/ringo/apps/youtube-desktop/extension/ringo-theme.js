/* Live Ringo appearance / accent / Liquid Glass token sync for YouTube Desktop. */
(function (root) {
  'use strict';

  const TOKEN_MAP = {
    accent: 'accent',
    onAccent: 'on-accent',
    accentText: 'accent-text',
    accentSoft: 'accent-soft',
    windowBg: 'window-bg',
    viewBg: 'view-bg',
    headerBg: 'header-bg',
    sidebarBg: 'sidebar-bg',
    cardBg: 'card-bg',
    dialogBg: 'dialog-bg',
    fg: 'fg',
    fgMuted: 'fg-muted',
    fgTertiary: 'fg-tertiary',
    border: 'border',
    borderStrong: 'border-strong',
    sep: 'sep',
    hover: 'hover',
    active: 'active',
    capsuleBg: 'capsule-bg',
    capsuleHover: 'capsule-hover',
    fieldBg: 'field-bg',
    highlight: 'highlight',
    error: 'error',
    success: 'success'
  };

  const HEX_RE = /^#[0-9a-fA-F]{6}$/;
  const RGB_RE = /^rgba?\(\s*(\d{1,3})\s*,\s*(\d{1,3})\s*,\s*(\d{1,3})(?:\s*,\s*(0|1|0?\.\d+|1\.0+))?\s*\)$/;
  const shadowHosts = new Set();
  let lastTheme = null;
  let lastFetchAt = 0;

  function isSafeCssColor(value) {
    if (typeof value !== 'string') return false;
    const trimmed = value.trim();
    if (!trimmed || trimmed.length > 64) return false;
    if (HEX_RE.test(trimmed)) return true;
    const m = trimmed.match(RGB_RE);
    if (!m) return false;
    const r = Number(m[1]);
    const g = Number(m[2]);
    const b = Number(m[3]);
    if (r > 255 || g > 255 || b > 255) return false;
    if (m[4] !== undefined) {
      const a = Number(m[4]);
      if (!Number.isFinite(a) || a < 0 || a > 1) return false;
    }
    return true;
  }

  function writeModeTokens(style, mode, obj) {
    if (!obj || typeof obj !== 'object') return;
    for (const [key, cssSlug] of Object.entries(TOKEN_MAP)) {
      const val = obj[key];
      if (isSafeCssColor(val)) {
        style.setProperty(`--ringo-${mode}-${cssSlug}`, val.trim());
      }
    }
  }

  function applyThemeToElement(theme, el) {
    if (!el || !el.style || typeof el.style.setProperty !== 'function') return false;
    if (!theme || typeof theme !== 'object' || theme.version !== 1) return false;

    writeModeTokens(el.style, 'light', theme.light);
    writeModeTokens(el.style, 'dark', theme.dark);

    if (typeof theme.glassTint === 'number' && Number.isFinite(theme.glassTint)) {
      const clamped = Math.max(0, Math.min(1, theme.glassTint));
      const rounded = Math.round(clamped * 1000) / 1000;
      el.style.setProperty('--ringo-glass-tint', String(rounded));
    }

    if (theme.appearance === 'light' || theme.appearance === 'dark') {
      if (typeof el.setAttribute === 'function') {
        el.setAttribute('data-ringo-appearance', theme.appearance);
      }
    }
    return true;
  }

  function applyTheme(theme, targetEl) {
    const docRoot = typeof document !== 'undefined' ? document.documentElement : null;
    const target = targetEl || docRoot;
    if (!applyThemeToElement(theme, target)) return false;

    if (!targetEl || targetEl === docRoot) {
      lastTheme = theme;
      for (const host of Array.from(shadowHosts)) {
        if (host && host.isConnected === false) {
          shadowHosts.delete(host);
          continue;
        }
        applyThemeToElement(theme, host);
      }
    }
    return true;
  }

  function syncShadowHost(host) {
    if (!host || !host.style) return false;
    shadowHosts.add(host);
    if (lastTheme) return applyThemeToElement(lastTheme, host);
    return false;
  }

  async function refreshTheme(force) {
    if (typeof chrome === 'undefined' || !chrome.runtime || typeof chrome.runtime.sendMessage !== 'function') {
      return null;
    }
    const now = Date.now();
    if (!force && now - lastFetchAt < 1500) return lastTheme;
    lastFetchAt = now;
    try {
      const res = await chrome.runtime.sendMessage({ type: 'yd:get-theme', force: force === true });
      if (res && res.theme) {
        applyTheme(res.theme);
        return res.theme;
      }
    } catch (e) {}
    return null;
  }

  function bootstrap() {
    if (typeof document === 'undefined' || typeof window === 'undefined') return;
    if (typeof chrome === 'undefined' || !chrome.runtime) return;

    try {
      if (chrome.storage && chrome.storage.local && typeof chrome.storage.local.get === 'function') {
        chrome.storage.local.get(['ringoTheme']).then((stored) => {
          if (stored && stored.ringoTheme) applyTheme(stored.ringoTheme);
        }).catch(() => {});
      }
    } catch (e) {}

    refreshTheme(true);

    try {
      if (chrome.storage && chrome.storage.onChanged && typeof chrome.storage.onChanged.addListener === 'function') {
        chrome.storage.onChanged.addListener((changes, area) => {
          if (area === 'local' && changes && changes.ringoTheme && changes.ringoTheme.newValue) {
            applyTheme(changes.ringoTheme.newValue);
          }
        });
      }
    } catch (e) {}

    window.addEventListener('focus', () => { refreshTheme(false); });
    document.addEventListener('visibilitychange', () => {
      if (document.visibilityState === 'visible') refreshTheme(false);
    });
  }

  bootstrap();

  const api = {
    TOKEN_MAP,
    isSafeCssColor,
    applyTheme,
    syncShadowHost,
    refreshTheme
  };
  root.YDRingoTheme = api;
  if (typeof module !== 'undefined' && module.exports) module.exports = api;
})(globalThis);
