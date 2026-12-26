(function(){
  const EXT_ID = chrome.runtime.id;

  function isConnectTab() {
    try {
      if (new URL(location.href).searchParams.get('yd_connect') === '1') {
        sessionStorage.setItem('youtube-desktop-connect', '1');
        return true;
      }
      return sessionStorage.getItem('youtube-desktop-connect') === '1';
    } catch (e) {
      return false;
    }
  }

  function mountNav() {
    if (document.getElementById('yd-gemini-connection-nav')) return;
    const host = document.createElement('div');
    host.id = 'yd-gemini-connection-nav';
    const shadow = host.attachShadow({ mode: 'open' });

    const style = document.createElement('style');
    style.textContent = `
      aside {
        position: fixed;
        top: 84px;
        right: 16px;
        z-index: 2147483000;
        max-width: min(312px, calc(100vw - 32px));
        background: var(--ringo-light-dialog-bg, rgba(250, 250, 252, 0.90));
        backdrop-filter: blur(24px) saturate(180%);
        -webkit-backdrop-filter: blur(24px) saturate(180%);
        color: var(--ringo-light-fg, rgba(0, 0, 0, 0.86));
        border: 1px solid var(--ringo-light-border, rgba(0, 0, 0, 0.10));
        border-radius: 16px;
        box-shadow: inset 0 1px 0 var(--ringo-light-highlight, rgba(255, 255, 255, 0.82)), 0 12px 32px rgba(0, 0, 0, 0.16);
        padding: 14px;
        font-family: "Geist", "IBM Plex Sans JP", "Noto Sans CJK JP", "Noto Sans JP", system-ui, sans-serif;
        font-size: 13px;
      }
      @media (prefers-color-scheme: dark) {
        aside {
          background: var(--ringo-dark-dialog-bg, rgba(42, 45, 56, 0.90));
          color: var(--ringo-dark-fg, rgba(255, 255, 255, 0.92));
          border-color: var(--ringo-dark-border, rgba(255, 255, 255, 0.14));
          box-shadow: inset 0 1px 0 var(--ringo-dark-highlight, rgba(255, 255, 255, 0.11)), 0 16px 40px rgba(0, 0, 0, 0.45);
        }
      }
      button {
        display: block;
        width: 100%;
        min-height: 36px;
        margin-bottom: 8px;
        background: var(--ringo-light-accent, #0088ff);
        color: var(--ringo-light-on-accent, #ffffff);
        border: none;
        border-radius: 999px;
        cursor: pointer;
        font-family: inherit;
        font-size: 13px;
        font-weight: 600;
        box-shadow: inset 0 1px 0 rgba(255, 255, 255, 0.24), 0 1px 3px rgba(0, 0, 0, 0.14);
        transition: opacity 120ms ease;
      }
      @media (prefers-color-scheme: dark) {
        button {
          background: var(--ringo-dark-accent, #0a84ff);
          color: var(--ringo-dark-on-accent, #ffffff);
        }
      }
      button:hover:not(:disabled) { opacity: 0.92; }
      button:disabled { opacity: 0.5; cursor: not-allowed; }
      button:focus-visible { outline: 2px solid var(--ringo-light-accent, #0088ff); outline-offset: 2px; }
      .note {
        margin-top: 2px;
        line-height: 1.45;
        font-size: 12px;
        color: var(--ringo-light-fg-muted, rgba(0, 0, 0, 0.54));
      }
      @media (prefers-color-scheme: dark) {
        .note { color: var(--ringo-dark-fg-muted, rgba(235, 235, 245, 0.62)); }
      }
    `;

    const aside = document.createElement('aside');
    const btn = document.createElement('button');
    btn.type = 'button';
    btn.textContent = '← YouTubeへ戻る';
    const note = document.createElement('div');
    note.className = 'note';
    note.textContent = 'ログイン後、YouTubeへ戻って再試行してください';

    aside.appendChild(btn);
    aside.appendChild(note);
    shadow.appendChild(style);
    shadow.appendChild(aside);
    document.body.appendChild(host);
    if (globalThis.YDRingoTheme && typeof globalThis.YDRingoTheme.syncShadowHost === 'function') {
      globalThis.YDRingoTheme.syncShadowHost(host);
    }

    btn.addEventListener('click', async () => {
      btn.disabled = true;
      note.textContent = '処理中...';
      try {
        sessionStorage.removeItem('youtube-desktop-connect');
      } catch (e) {}

      try {
        const res = await chrome.runtime.sendMessage({ type: 'yd:return-youtube' });
        if (res && res.ok === true) {
          try {
            sessionStorage.removeItem('youtube-desktop-connect');
          } catch (e) {}
        } else {
          throw new Error('fail');
        }
      } catch (e) {
        try {
          sessionStorage.setItem('youtube-desktop-connect', '1');
        } catch (e2) {}
        note.textContent = 'YouTubeに戻れませんでした。もう一度お試しください。';
        btn.disabled = false;
      }
    });

    // reuse original host
    const observer = new MutationObserver(() => {
      if (!host.isConnected) {
        document.body.appendChild(host);
      }
    });
    observer.observe(document.body, { childList: true });
  }

  if (isConnectTab()) {
    if (document.body) {
      mountNav();
    } else {
      document.addEventListener('DOMContentLoaded', mountNav, { once: true });
    }
  }
  const HEARTBEAT_INTERVAL_MS = 15000;
  const TIMEOUT_MS = 150000;
  const STABLE_DURATION_MS = 5000;
  const STABLE_DURATION_FAST_MS = 1000;
  const POLL_INTERVAL_MS = 800;
  const COMPOSER_WAIT_MS = 20000;
  const SUBMIT_WAIT_MS = 10000;

  let activeRequestId = null;
  let heartbeatTimer = null;
  let pollTimer = null;
  let startTime = Date.now();

  function sendHeartbeat() {
    try {
      const p = chrome.runtime.sendMessage({ type: 'yd:gemini-heartbeat' });
      if (p && typeof p.catch === 'function') p.catch(() => {});
    } catch (e) {}
  }

  function startHeartbeat() {
    if (heartbeatTimer) clearInterval(heartbeatTimer);
    heartbeatTimer = setInterval(sendHeartbeat, HEARTBEAT_INTERVAL_MS);
  }

  function stopHeartbeat() {
    if (heartbeatTimer) clearInterval(heartbeatTimer);
    heartbeatTimer = null;
  }

  function isVisibleElement(el) {
    if (!el) return false;
    try {
      let node = el;
      while (node) {
        if (node.hidden === true || node.getAttribute('aria-hidden') === 'true') return false;
        node = node.parentElement;
      }
      const style = window.getComputedStyle(el);
      if (style.display === 'none' || style.visibility === 'hidden' || style.visibility === 'collapse') return false;
      const rects = el.getClientRects();
      if (!rects.length) return false;
      const isFixed = style.position === 'fixed';
      if (isFixed) {
        for (const r of rects) {
          if (r.width > 0 && r.height > 0) return true;
        }
        return false;
      }
      if (el.offsetParent === null) return false;
      return true;
    } catch (e) {
      return false;
    }
  }

  function getComposer() {
    const selectors = [
      'rich-textarea .ql-editor[contenteditable="true"]',
      'div[contenteditable="true"][role="textbox"]',
      'textarea'
    ];
    for (const sel of selectors) {
      const els = document.querySelectorAll(sel);
      for (const el of els) {
        if (isVisibleElement(el)) return el;
      }
    }
    return null;
  }

  function isLoginRequired() {
    const links = Array.from(document.querySelectorAll('a'));
    for (const a of links) {
      if (a.href.includes('accounts.google.com') && a.offsetParent !== null) {
        const text = a.innerText || a.textContent;
        if (/Sign in|ログイン|Sign in/i.test(text)) return true;
      }
    }

    const loginRegex = /^(ログイン|Sign in)$/i;
    const nodes = Array.from(document.querySelectorAll('button, [role="button"]'));
    for (const el of nodes) {
      if (el.offsetParent === null) continue;
      const text = (el.innerText || el.textContent || '').trim();
      if (loginRegex.test(text)) return true;
    }

    return false;
  }

  function setComposerText(text, videoId) {
    const composer = getComposer();
    if (!composer) return false;

    try {
      if (typeof text !== 'string' || typeof videoId !== 'string') return false;
      if (!/^[a-zA-Z0-9_-]{11}$/.test(videoId)) return false;

      const canonicalURL = `https://www.youtube.com/watch?v=${videoId}`;
      const normalize = value => String(value).replace(/\r\n?/g, '\n').trim();
      const normalizedPrompt = normalize(text);

      const foldForComparison = value => String(value).replace(/\s+/g, ' ').trim();

      if (!normalizedPrompt.includes(canonicalURL)) return false;

      let existingText = '';
      if (composer.tagName === 'TEXTAREA') {
        existingText = composer.value || '';
      } else {
        existingText = composer.innerText || composer.textContent || '';
      }

      const normalizedExisting = normalize(existingText);
      if (normalizedExisting !== '') return false;

      composer.focus();

      let success = false;

      if (composer.tagName === 'TEXTAREA') {
        const nativeInputValueSetter = Object.getOwnPropertyDescriptor(window.HTMLTextAreaElement.prototype, 'value').set;
        if (!nativeInputValueSetter) return false;
        nativeInputValueSetter.call(composer, normalizedPrompt);
        composer.dispatchEvent(new Event('input', { bubbles: true }));

        const finalText = normalize(composer.value);
        success = (finalText === normalizedPrompt && finalText.includes(canonicalURL));
      } else {
        document.execCommand('insertText', false, normalizedPrompt);

        const currentText = composer.innerText || composer.textContent || '';
        const normalizedCurrent = normalize(currentText);
        if (foldForComparison(normalizedCurrent) !== foldForComparison(normalizedPrompt)) return false;

        composer.dispatchEvent(new InputEvent('input', { bubbles: true }));

        const finalText = normalize(composer.innerText || composer.textContent || '');
        success = (foldForComparison(finalText) === foldForComparison(normalizedPrompt) && finalText.includes(canonicalURL));
      }

      return success;
    } catch (e) {
      return false;
    }
  }

  function isCurrentComposerPrompt(prompt, videoId) {
    try {
      const composer = getComposer();
      if (!composer) return false;

      if (typeof prompt !== 'string' || typeof videoId !== 'string') return false;
      if (!/^[a-zA-Z0-9_-]{11}$/.test(videoId)) return false;

      const canonicalURL = `https://www.youtube.com/watch?v=${videoId}`;
      const normalize = value => String(value).replace(/\r\n?/g, '\n').trim();
      const normalizedPrompt = normalize(prompt);

      if (!normalizedPrompt.includes(canonicalURL)) return false;

      let currentText = '';
      if (composer.tagName === 'TEXTAREA') {
        currentText = composer.value || '';
      } else {
        currentText = composer.innerText || composer.textContent || '';
      }

      const normalizedCurrent = normalize(currentText);

      if (!normalizedCurrent.includes(canonicalURL)) return false;

      if (composer.tagName === 'TEXTAREA') {
        return normalizedCurrent === normalizedPrompt;
      }

      const foldForComparison = value => String(value).replace(/\s+/g, ' ').trim();
      return foldForComparison(normalizedCurrent) === foldForComparison(normalizedPrompt);
    } catch (e) {
      return false;
    }
  }

  function getSubmitButton() {
    const labels = ['Send message', 'Send', '送信', 'メッセージを送信', 'プロンプトを送信'];
    const buttons = Array.from(document.querySelectorAll('button'));
    for (const btn of buttons) {
      if (!isVisibleElement(btn)) continue;
      if (btn.disabled || btn.getAttribute('aria-disabled') === 'true') continue;
      const ariaLabel = (btn.getAttribute('aria-label') || '').trim();
      if (labels.includes(ariaLabel)) return btn;
      if (btn.dataset.testId === 'send-button') return btn;
      if (btn.classList.contains('send-button')) return btn;
    }
    return null;
  }

  function getResponseElements() {
    const elements = [];
    const seen = new Set();
    // Baseline: all model-response containers
    const containers = document.querySelectorAll('model-response');
    for (const container of containers) {
      if (seen.has(container)) continue;
      seen.add(container);
      elements.push(container);
    }
    return elements;
  }

  function hasStructuredContent(el) {
    return !!el.querySelector('h1,h2,h3,h4,h5,h6,ul,ol,strong,b,em,i,pre,table') ||
      el.querySelectorAll('p').length > 1;
  }

  function getResponseDetails(container) {
    if (!container || !container.matches('model-response')) return { text: '', formatVersion: 0 };

    const selectors = ['message-content .markdown', 'message-content'];

    for (const sel of selectors) {
      const nodes = container.querySelectorAll(sel);
      for (const el of nodes) {
        if (!isVisibleElement(el)) continue;
        if (el.closest('thoughts, model-thoughts, .thoughts, .thinking-content, [data-thoughts], .loading-thoughts')) continue;

        const hasStructure = hasStructuredContent(el);
        const formatted = hasStructure ? YDSummaryFormat.fromGemini(el).trim() : '';
        const text = formatted || (el.textContent || el.innerText || '').trim();
        if (text) return { text, formatVersion: formatted ? 2 : 0 };
      }
    }

    return { text: '', formatVersion: 0 };
  }

  function getResponseText(container) { return getResponseDetails(container).text; }

  function selectFreshResponse(baselineResponses) {
    const currentElements = getResponseElements();

    // Scan newest to last-first (reverse order of appearance, i.e., from end of array backwards)
    for (let i = currentElements.length - 1; i >= 0; i--) {
      const container = currentElements[i];

      if (!baselineResponses.has(container)) {
        // New container: accepts only nonempty visible actual response
        const text = getResponseText(container);
        if (text) return container;
      } else {
        // Existing container in baseline
        const initialText = baselineResponses.get(container);

        if (initialText && initialText.length > 0) {
          // Container ALREADY in baseline with initial text NONEMPTY: never accept
          continue;
        }

        // Existing initially empty container: accept if current getResponseText is nonempty
        const currentText = getResponseText(container);
        if (currentText) return container;
      }
    }

    return null;
  }

  function isStopVisible() {
    const labels = ['Stop response', 'Stop generating', '生成を停止', '回答を停止', '停止'];
    const buttons = Array.from(document.querySelectorAll('button'));
    for (const btn of buttons) {
      if (btn.offsetParent === null) continue;
      const ariaLabel = btn.getAttribute('aria-label');
      if (ariaLabel && labels.includes(ariaLabel)) return true;
      if (btn.classList.contains('stop-button')) return true;
    }
    return false;
  }

  function isResponseFinished(container) {
    if (container.hasAttribute('finished')) return true;
    const parent = container.closest('model-response');
    if (parent && parent.hasAttribute('finished')) return true;
    return false;
  }

  const DIAG_STAGES = ['start', 'login', 'composer-ready', 'input-verified', 'submit-ready', 'submitting', 'submitted', 'polling', 'complete', 'timeout', 'error-conversation', 'error-composer', 'error-input', 'error-input-state', 'error-submit', 'error-local'];

  function getDiagnosticPageState(modelResponseCount, messageContentCount) {
    try {
      if (modelResponseCount > 0 || messageContentCount > 0) return 'answer';

      const errorRegions = document.querySelectorAll('[role="alert"], [role="dialog"], .error-message, .error-container, .error-text');
      let textToClassify = '';
      for (const el of errorRegions) {
        if (isVisibleElement(el)) {
          textToClassify += (el.innerText || el.textContent || '') + ' ';
        }
      }

      if (!textToClassify.trim()) {
        const bodyText = document.body?.innerText || '';
        if (bodyText.length <= 200 && !document.querySelector('user-query, .user-query')) {
          textToClassify = bodyText;
        }
      }

      if (!textToClassify.trim()) return 'none';

      const normalized = textToClassify.replace(/\s+/g, ' ').trim().toLowerCase();

      if (/refused to connect|cannot be displayed in a frame|can't be displayed in a frame|接続が拒否されました/.test(normalized)) return 'frame-restricted';
      if (/gemini isn't available for this account|gemini is not available for this account|このアカウントでは gemini を利用できません|このアカウントではgeminiを利用できません/.test(normalized)) return 'account-error';
      if (/unusual traffic from your computer network|verify that you are human|ロボットではないことを確認|通常と異なるトラフィック/.test(normalized)) return 'captcha';
      if (/check your internet connection|check your connection|network error|インターネット接続を確認|ネットワークエラー|ネットワーク エラー/.test(normalized)) return 'network-error';
      if (/reload the page|reload this page|please reload|ページを再読み込みしてください|再読み込みしてください/.test(normalized)) return 'reload-required';
      if (/something went wrong|an error occurred|問題が発生しました|エラーが発生しました/.test(normalized)) return 'generic-error';

      return 'none';
    } catch (e) {
      return 'none';
    }
  }

  function logContentDiagnostic(requestId, stage, responseElement = null) {
    try {
      if (!chrome.storage.local.set) return;
      if (typeof requestId !== 'string' || !/^[A-Za-z0-9_-]{1,100}$/.test(requestId)) return;
      if (!DIAG_STAGES.includes(stage)) return;

      const now = Date.now();
      const elapsedMs = Math.max(0, now - startTime);
      const viewportW = Math.max(0, window.innerWidth);
      const viewportH = Math.max(0, window.innerHeight);
      const vis = document.visibilityState;
      const visibility = (vis === 'visible' || vis === 'hidden' || vis === 'prerender') ? vis : 'unknown';
      const modelResponseCount = document.querySelectorAll('model-response').length;
      const messageContentCount = document.querySelectorAll('message-content').length;
      const visibleMessageCount = Array.from(document.querySelectorAll('message-content')).filter(el => isVisibleElement(el)).length;
      const freshTextLength = responseElement ? getResponseText(responseElement).length : 0;
      const rawMessageTextLength = Array.from(document.querySelectorAll('model-response message-content')).reduce((sum, node) => sum + (node.textContent || '').trim().length, 0);
      const bodyTextLength = (document.body?.innerText || '').length;
      const stopVisible = isStopVisible();
      const finished = responseElement ? isResponseFinished(responseElement) === true : false;

      const readyState = ['loading', 'interactive', 'complete'].includes(document.readyState) ? document.readyState : 'unknown';
      const composer = getComposer();
      let composerKind = 'none';
      if (composer) {
        if (composer.tagName === 'TEXTAREA') {
          composerKind = 'textarea';
        } else if (composer.matches('rich-textarea .ql-editor[contenteditable="true"]')) {
          composerKind = 'quill';
        } else if (composer.matches('div[contenteditable="true"][role="textbox"]')) {
          composerKind = 'textbox';
        }
      }
      const pageState = getDiagnosticPageState(modelResponseCount, messageContentCount);

      const record = {
        requestId,
        stage,
        at: now,
        elapsedMs,
        viewportW,
        viewportH,
        visibility,
        modelResponseCount,
        messageContentCount,
        visibleMessageCount,
        freshTextLength,
        rawMessageTextLength,
        bodyTextLength,
        stopVisible,
        finished,
        readyState,
        composerKind,
        pageState
      };

      const p = chrome.storage.local.set({ ydGeminiContentDiagnostic: record });
      if (p && typeof p.catch === 'function') p.catch(() => {});
    } catch (e) {}
  }

  async function runSummary(requestId, videoId, title, prompt) {
    activeRequestId = requestId;
    startTime = Date.now();
    startHeartbeat();
    logContentDiagnostic(requestId, 'start');

    // Check for existing user query (fresh tab should be blank)
    const existingQuery = document.querySelector('user-query, .user-query');
    if (existingQuery) {
      logContentDiagnostic(requestId, 'error-conversation');
      stopHeartbeat();
      activeRequestId = null;
      return { requestId, videoId, status: 'error', message: 'Existing conversation detected' };
    }

    // Check login
    if (isLoginRequired()) {
      logContentDiagnostic(requestId, 'login');
      stopHeartbeat();
      activeRequestId = null;
      return { requestId, videoId, status: 'login', message: 'Sign-in required' };
    }

    // Wait for composer to appear (max 20s)
    let composerFound = false;
    const composerWaitStart = Date.now();
    while (Date.now() - composerWaitStart < COMPOSER_WAIT_MS) {
      if (getComposer()) {
        composerFound = true;
        break;
      }
      await new Promise(r => setTimeout(r, POLL_INTERVAL_MS));
    }

    if (!composerFound) {
      logContentDiagnostic(requestId, 'error-composer');
      stopHeartbeat();
      activeRequestId = null;
      return { requestId, videoId, status: 'error', message: 'Composer not found', retryable: true };
    }

    logContentDiagnostic(requestId, 'composer-ready');

    if (isLoginRequired()) {
      logContentDiagnostic(requestId, 'login');
      stopHeartbeat();
      activeRequestId = null;
      return { requestId, videoId, status: 'login', message: 'Sign-in required' };
    }

    // Set text BEFORE finding submit
    if (!setComposerText(prompt, videoId)) {
      logContentDiagnostic(requestId, 'error-input');
      stopHeartbeat();
      activeRequestId = null;
      return { requestId, videoId, status: 'error', message: 'Geminiの入力欄へ動画URLを入力できませんでした。「Gemini に接続」で画面を確認してから再試行してください。' };
    }

    logContentDiagnostic(requestId, 'input-verified');

    // Poll for enabled send button up to 10s
    let submitBtn = null;
    const submitWaitStart = Date.now();
    while (Date.now() - submitWaitStart < SUBMIT_WAIT_MS) {
      submitBtn = getSubmitButton();
      if (submitBtn) break;
      await new Promise(r => setTimeout(r, POLL_INTERVAL_MS));
    }

    if (!submitBtn) {
      logContentDiagnostic(requestId, 'error-submit');
      stopHeartbeat();
      activeRequestId = null;
      return { requestId, videoId, status: 'error', message: 'Geminiの送信ボタンを確認できませんでした。「Gemini に接続」で画面を確認してから再試行してください。', retryable: true };
    }

    logContentDiagnostic(requestId, 'submit-ready');

    if (isLoginRequired()) {
      logContentDiagnostic(requestId, 'login');
      stopHeartbeat();
      activeRequestId = null;
      return { requestId, videoId, status: 'login', message: 'Sign-in required' };
    }

    if (!isCurrentComposerPrompt(prompt, videoId)) {
      logContentDiagnostic(requestId, 'error-input-state');
      stopHeartbeat();
      activeRequestId = null;
      return { requestId, videoId, status: 'error', message: '読み込み中にGeminiの入力が変更されました。自動で再試行します。', retryable: true };
    }

    // Baseline responses
    const baselineResponses = new Map();
    const baselineElements = getResponseElements();
    for (const el of baselineElements) {
      let concatenatedText = '';
      const msgContentNodes = el.querySelectorAll('message-content');
      for (const node of msgContentNodes) {
        // Capture concatenated trimmed textContent from actual message-content nodes
        // Including hidden old nonempty answer so it never becomes new answer
        const t = (node.textContent || '').trim();
        if (t) {
          concatenatedText += t;
        }
      }
      baselineResponses.set(el, concatenatedText);
    }

    // Submit ONCE
    logContentDiagnostic(requestId, 'submitting');
    submitBtn.click();
    logContentDiagnostic(requestId, 'submitted');

    // Poll for response
    let lastText = '';
    let stableSince = 0;
    let lastDiagnosticPollAt = Date.now();

    return new Promise((resolve, reject) => {
      pollTimer = setInterval(() => {
        try {
        if (Date.now() - startTime > TIMEOUT_MS) {
          logContentDiagnostic(requestId, 'timeout');
          clearInterval(pollTimer);
          stopHeartbeat();
          activeRequestId = null;
          resolve({ requestId, videoId, status: 'error', message: 'Timeout' });
          return;
        }

        const newElement = selectFreshResponse(baselineResponses);
        if (Date.now() - lastDiagnosticPollAt >= 15000) {
          lastDiagnosticPollAt = Date.now();
          logContentDiagnostic(requestId, 'polling', newElement);
        }
        if (!newElement) return;

        const details = getResponseDetails(newElement);
        const responseText = details.text;

        if (!responseText) return;

        // Check completion
        const finished = isResponseFinished(newElement);
        const stopVisible = isStopVisible();

        if (responseText === lastText) {
          if (!stableSince) stableSince = Date.now();
          const stableDuration = Date.now() - stableSince;

          // Completion criteria:
          // 1. Explicit finish attribute AND text stable >= 1s
          // 2. Text stable >= 5s AND no stop button
          if (finished && details.formatVersion === 2 && !stopVisible && stableDuration >= STABLE_DURATION_FAST_MS) {
            logContentDiagnostic(requestId, 'complete', newElement);
            clearInterval(pollTimer);
            stopHeartbeat();
            activeRequestId = null;
            resolve({ requestId, videoId, status: 'ok', text: responseText.slice(0, 30000), formatVersion: details.formatVersion });
          } else if (stableDuration >= STABLE_DURATION_MS && !stopVisible) {
            logContentDiagnostic(requestId, 'complete', newElement);
            clearInterval(pollTimer);
            stopHeartbeat();
            activeRequestId = null;
            resolve({ requestId, videoId, status: 'ok', text: responseText.slice(0, 30000), formatVersion: details.formatVersion });
          }
        } else {
          lastText = responseText;
          stableSince = 0;
        }
      } catch (e) {
          reject(e);
        }
      }, POLL_INTERVAL_MS);
    });
  }

function handleGeminiRun(msg, sendResponse) {
    const { requestId, videoId, title, prompt } = msg;

    // Validate requestId
    if (typeof requestId !== 'string' || requestId.length > 100) {
        sendResponse({ requestId, videoId, status: 'error', message: 'Invalid requestId' });
        return false;
    }

    // Validate videoId
    if (typeof videoId !== 'string' || !videoId.match(/^[a-zA-Z0-9_-]{11}$/)) {
        sendResponse({ requestId, videoId, status: 'error', message: 'Invalid videoId' });
        return false;
    }

    // Validate prompt
    if (typeof prompt !== 'string' || prompt.length > 5000) {
        sendResponse({ requestId, videoId, status: 'error', message: 'Invalid prompt' });
        return false;
    }

    // Check if prompt includes canonical YouTube URL for videoId
    const canonicalUrl = `https://www.youtube.com/watch?v=${videoId}`;
    if (!prompt.includes(canonicalUrl)) {
        sendResponse({ requestId, videoId, status: 'error', message: 'Prompt missing canonical URL' });
        return false;
    }

    // Busy guard
    if (activeRequestId) {
        sendResponse({ requestId, videoId, status: 'error', message: 'Busy' });
        return false;
    }

    runSummary(requestId, videoId, title, prompt).then(res => {
        sendResponse(res);
    }).catch(e => {
        logContentDiagnostic(requestId, 'error-local');
        sendResponse({ requestId, videoId, status: 'error', message: String(e) });
    }).finally(() => {
        if (pollTimer) {
            clearInterval(pollTimer);
            pollTimer = null;
        }
        stopHeartbeat();
        activeRequestId = null;
    });
    return true; // Keep channel open
}

// Restore formatting from an existing conversation without submitting a prompt.
// Both the original video request and the exact cached answer must match the
// same conversation turn; later messages in the conversation are ignored.
function handleGeminiRead(msg, sendResponse) {
    const { requestId, videoId, originalText, restoreUrl } = msg;
    if (typeof requestId !== 'string' || !requestId || requestId.length > 100 ||
        typeof videoId !== 'string' || !/^[a-zA-Z0-9_-]{11}$/.test(videoId) ||
        typeof originalText !== 'string' || !originalText.trim() || originalText.length > 30000 ||
        typeof restoreUrl !== 'string' || location.href !== restoreUrl) {
      sendResponse({ requestId, videoId, status: 'error', message: 'Invalid restore request' });
      return false;
    }
    if (activeRequestId) {
      sendResponse({ requestId, videoId, status: 'error', message: 'Busy' });
      return false;
    }
    activeRequestId = requestId;
    startHeartbeat();
    const canonical = `https://www.youtube.com/watch?v=${videoId}`;
    function referencesVideo(text) {
      let at = -1;
      while ((at = text.indexOf(canonical, at + 1)) !== -1) {
        const next = text[at + canonical.length];
        if (!next || !/[A-Za-z0-9_-]/.test(next)) return true;
      }
      return false;
    }
    // Line breaks in the saved text and in the page can differ; the characters themselves must not.
    const squash = value => String(value).replace(/\s+/g, '');
    const deadline = Date.now() + 18000;
    let stableText = '';
    let stableSince = 0;

    (async () => {
      while (Date.now() < deadline && location.href === restoreUrl) {
        if (isLoginRequired()) return { requestId, videoId, status: 'login', message: 'Sign-in required' };
        const matches = [];
        for (const turn of document.querySelectorAll('.conversation-container')) {
          const queries = turn.querySelectorAll('user-query');
          const responses = turn.querySelectorAll('model-response');
          if (queries.length !== 1 || responses.length !== 1 ||
              !referencesVideo(queries[0].textContent || '')) continue;
          for (const el of responses[0].querySelectorAll('message-content .markdown')) {
            if (!isVisibleElement(el) || el.closest('thoughts, model-thoughts, .thoughts, .thinking-content, [data-thoughts], .loading-thoughts')) continue;
            if (squash(el.textContent || '') !== squash(originalText)) continue;
            if (!hasStructuredContent(el)) continue;
            const text = YDSummaryFormat.fromGemini(el).trim();
            if (text && text.length <= 30000) matches.push(text);
          }
        }
        if (matches.length === 1) {
          if (matches[0] !== stableText) { stableText = matches[0]; stableSince = Date.now(); }
          else if (Date.now() - stableSince >= 1000)
            return { requestId, videoId, status: 'ok', text: stableText };
        } else { stableText = ''; stableSince = 0; }
        await new Promise(resolve => setTimeout(resolve, 500));
      }
      return { requestId, videoId, status: 'error', message: 'Cached conversation could not be matched' };
    })().then(sendResponse).catch(() => {
      sendResponse({ requestId, videoId, status: 'error', message: 'Cached conversation could not be read' });
    }).finally(() => { stopHeartbeat(); activeRequestId = null; });
    return true;
}

chrome.runtime.onMessage.addListener((msg, sender, sendResponse) => {
    if (sender.id !== EXT_ID) return false;
    if (sender.tab) return false; // Message from worker, not tab

    if (msg.type === 'yd:gemini-ping') {
        sendResponse({ ok: true });
        return false;
    }

    if (msg.type === 'yd:gemini-run') {
        return handleGeminiRun(msg, sendResponse);
    }
    if (msg.type === 'yd:gemini-read') {
        return handleGeminiRead(msg, sendResponse);
    }
});

  window.addEventListener('beforeunload', () => {
    stopHeartbeat();
    if (pollTimer) clearInterval(pollTimer);
  });
})();
