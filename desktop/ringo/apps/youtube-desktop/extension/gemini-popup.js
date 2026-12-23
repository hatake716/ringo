// gemini-popup.js
// Classic service worker script (no module imports).
//
// Public interface: globalThis.YDGeminiFrame = { run }
//
// Runs a Gemini request by opening a temporary minimized popup window on
// https://gemini.google.com/app, pinging the tab's top frame until it is
// available, then sending exactly one 'yd:gemini-run' message.
//
// Request keys: requestId,videoId,title,prompt.
// Response: { requestId, videoId, status: 'ok' | 'error' | 'login',
//             text?, message?, url?, retryable? }
//
// Existing permissions include storage, tabs, alarms. Chrome APIs are
// promise-based. Managed tab registration/unregistration is provided by
// globalThis.YDGemini.registerManagedTab / unregisterManagedTab (implemented
// elsewhere).
//
// Session records are keyed by the window this code created, so the sweep can
// only ever touch windows this code owns. A record is persisted before the
// first send, and is deleted only once the window is confirmed gone.
//
// NOTE ON RACE: A race exists between popup window creation and persistence
// of the session record. If the service worker dies after the window is
// created but before chrome.storage.session.set resolves, the window cannot
// be swept by this code because no record exists. This cannot be covered;
// the record is created only by this code.

(function () {
  'use strict';

  var GEMINI_ORIGIN = 'https://gemini.google.com';
  var SESSION_PREFIX = 'yd:gemini-popup:';
  var ALARM_PREFIX = 'yd:gemini-popup:';
  var OVERALL_CAP_MS = 180000;
  var PING_INTERVAL_MS = 1000;

  // One run at a time: holds running work and delayed create cleanup until
  // the session settles. Declared before run() uses it.
  var activeJob = null;

  // ---------------------------------------------------------------------------
  // Validation helpers
  // ---------------------------------------------------------------------------

  function isValidRequestId(id) {
    return typeof id === 'string' && id.length > 0 && id.length <= 256;
  }

  // YouTube video ids are exactly 11 characters.
  function isValidVideoId(id) {
    return typeof id === 'string' && /^[A-Za-z0-9_-]{11}$/.test(id);
  }

  function isValidTitle(title) {
    return typeof title === 'string' && title.length <= 1000;
  }

  // Prompt must be non-empty, bounded, and must contain the canonical
  // YouTube watch URL for the exact videoId being summarized.
  function isValidPrompt(prompt, videoId) {
    if (typeof prompt !== 'string') return false;
    if (prompt.length < 1 || prompt.length > 30000) return false;
    var canonical = 'https://www.youtube.com/watch?v=' + videoId;
    return prompt.indexOf(canonical) !== -1;
  }

  function validateRequest(request) {
    if (!request || typeof request !== 'object') return false;
    var keys = Object.keys(request);
    for (var i = 0; i < keys.length; i++) {
      var k = keys[i];
      if (k !== 'requestId' && k !== 'videoId' && k !== 'title' && k !== 'prompt' &&
          k !== 'restoreUrl' && k !== 'originalText') {
        return false;
      }
    }
    if (!isValidRequestId(request.requestId)) return false;
    if (!isValidVideoId(request.videoId)) return false;
    if (!isValidTitle(request.title)) return false;
    if (request.restoreUrl !== undefined) {
      if (!isConversationUrl(request.restoreUrl) || typeof request.originalText !== 'string' ||
          !request.originalText.trim() || request.originalText.length > 30000) return false;
    } else if (!isValidPrompt(request.prompt, request.videoId)) return false;
    return true;
  }

  function isValidNumericId(value) {
    return typeof value === 'number' && Number.isInteger(value) && value >= 0;
  }

  // Trusted Gemini app URLs: origin must be exactly https://gemini.google.com
  // and the path must be /app, /app/<...>, /u/<digits>/app, or a
  // conversation path below those (e.g. /app/abc123, /u/1/app/abc123).
  function isGeminiAppUrl(url) {
    if (typeof url !== 'string') return false;
    var parsed;
    try {
      parsed = new URL(url);
    } catch (e) {
      return false;
    }
    if (parsed.origin !== GEMINI_ORIGIN) return false;
    var pathname = parsed.pathname;
    if (pathname === '/app') return true;
    if (pathname.indexOf('/app/') === 0) return true;
    if (/^\/u\/\d+\/app(\/.*)?$/.test(pathname)) return true;
    return false;
  }

  function isConversationUrl(url) {
    try {
      var parsed = new URL(url);
      return parsed.origin === GEMINI_ORIGIN && !parsed.username && !parsed.password &&
        !parsed.port && !parsed.search && !parsed.hash &&
        /^(?:\/u\/\d+)?\/app\/[A-Za-z0-9_-]+\/?$/.test(parsed.pathname);
    } catch (_) { return false; }
  }

  function sessionKey(windowId) {
    return SESSION_PREFIX + windowId;
  }

  // Confirmed missing-window wording from windows.get. Only this pattern
  // proves the window is gone; any other get failure is an unknown state and
  // must preserve the record for retry.
  function isMissingWindowError(error) {
    var message = (error && error.message) ? String(error.message) : '';
    return /no window with id|invalid window id/i.test(message);
  }

  // ---------------------------------------------------------------------------
  // Worker death cleanup: sweep expired session records and close ONLY the
  // windows matching recorded valid numeric ids.
  // ---------------------------------------------------------------------------

  async function sweepExpiredRecords() {
    var keys;
    try {
      keys = await chrome.storage.session.get();
    } catch (e) {
      // Storage unavailable; preserve everything for retry.
      return;
    }
    var keyNames = Object.keys(keys);
    for (var i = 0; i < keyNames.length; i++) {
      var key = keyNames[i];
      if (key.indexOf(SESSION_PREFIX) !== 0) continue;
      var rec = keys[key];
      if (!rec || typeof rec !== 'object') {
        // Malformed record: remove it, no window id known.
        try {
          await chrome.storage.session.remove(key);
        } catch (e) { /* preserve for retry */ }
        continue;
      }
      var windowId = rec.windowId;
      var deadline = rec.deadline;
      if (!isValidNumericId(windowId)) {
        // Invalid recorded id: never close any window for it.
        try {
          await chrome.storage.session.remove(key);
        } catch (e) { /* preserve for retry */ }
        continue;
      }
      if (typeof deadline !== 'number' || !Number.isFinite(deadline)) {
        // Invalid deadline: cannot decide expiry; keep record.
        continue;
      }
      if (Date.now() < deadline) {
        // Not expired yet.
        continue;
      }
      // Expired: attempt to close the recorded window only.
      // Only the known missing-window wording confirms the window is gone;
      // any other windows.get failure preserves the record and re-schedules
      // the one-shot alarm. windows.remove failing while the window still
      // exists likewise preserves the record and re-schedules the alarm.
      var windowRemoved = false;
      var windowExists = false;
      try {
        await chrome.windows.get(windowId);
        windowExists = true;
      } catch (e) {
        if (isMissingWindowError(e)) {
          windowRemoved = true; // confirmed missing
        } else {
          // Unknown get failure: preserve record and re-schedule the
          // one-shot alarm so a retry can happen.
          try {
            await chrome.alarms.create(ALARM_PREFIX + windowId, { when: Date.now() + 60000 });
          } catch (e2) { /* preserve for retry */ }
          continue;
        }
      }
      if (windowExists) {
        try {
          await chrome.windows.remove(windowId);
          windowRemoved = true;
        } catch (e) {
          // Removal failed: keep record and re-schedule the one-shot alarm
          // for the next cleanup.
          windowRemoved = false;
          try {
            await chrome.alarms.create(ALARM_PREFIX + windowId, { when: Date.now() + 60000 });
          } catch (e2) { /* preserve for retry */ }
        }
      }
      if (windowRemoved) {
        // Remove session record and clear matching alarm ONLY after the
        // window was removed or confirmed missing.
        try {
          await chrome.storage.session.remove(key);
        } catch (e) { /* preserve for retry */ }
        try {
          await chrome.alarms.clear(ALARM_PREFIX + windowId);
        } catch (e) { /* preserve for retry */ }
      }
      // If close failed, leave session record and alarm intact.
    }
  }

  // Register the alarm listener synchronously at script evaluation time.
  chrome.alarms.onAlarm.addListener(function (alarm) {
    if (alarm && typeof alarm.name === 'string' && alarm.name.indexOf(ALARM_PREFIX) === 0) {
      // Sweep asynchronously from alarm events.
      sweepExpiredRecords().catch(function () { /* guard cleanup failures */ });
    }
  });

  // Sweep once on startup, asynchronously.
  sweepExpiredRecords().catch(function () { /* guard cleanup failures */ });

  // ---------------------------------------------------------------------------
  // Ping loop: inspect the tab URL, then poll the top frame until it answers
  // {ok:true} within deadline. Returns a structured result:
  //   {ok:true}                                - content script answered
  //   {ok:false,status:'error'|'login',...}    - terminal redirect detected
  //   {ok:false}                               - deadline passed / fatal ping
  // ---------------------------------------------------------------------------

  function isReceiverNotFound(error) {
    var message = (error && error.message) ? String(error.message) : String(error || '');
    // Chrome's exact wording is case-insensitive-matched: "Could not
    // establish connection. Receiving end does not exist."
    if (/receiving end does not exist/i.test(message)) return true;
    return message.indexOf('receiver') !== -1 && message.indexOf('not found') !== -1;
  }

  function pingOnce(tabId) {
    return chrome.tabs.sendMessage(tabId, { type: 'yd:gemini-ping' }, { frameId: 0 })
      .then(function (response) {
        if (response && response.ok === true) {
          return { ok: true };
        }
        return { ok: false };
      })
      .catch(function (e) {
        // Receiver not found => content script not ready yet, safe to poll.
        // Any other error (e.g. extension context revoked) is not safe to
        // retry: surface it so the loop stops.
        if (isReceiverNotFound(e)) {
          return { ok: false };
        }
        return { ok: false, fatal: true };
      });
  }

  // Classify a tab URL observed during the ping loop. Returns null for
  // loading states (undefined, empty, about:blank) so the loop keeps
  // waiting, a structured terminal result for known redirect origins, and
  // 'trusted' for a Gemini app URL so the existing ping proceeds.
  function classifyPingUrl(url) {
    if (url === undefined || url === null || url === '' || url === 'about:blank') {
      return null; // loading state: continue waiting within the deadline
    }
    var parsed;
    try {
      parsed = new URL(url);
    } catch (e) {
      // Unparseable URL: cannot classify; keep waiting.
      return null;
    }
    if (parsed.origin === 'https://www.google.com') {
      var pathname = parsed.pathname;
      if (pathname === '/sorry' || pathname.indexOf('/sorry/') === 0) {
        // Empirical E2E: popup redirected to Google's confirmation page, so
        // the content script is absent and pinging would burn the full
        // deadline. Report the state without claiming a cause.
        return {
          ok: false,
          status: 'error',
          message: 'Googleの確認画面が表示されています。「Geminiに接続」で状態を確認してください。',
          retryable: false,
        };
      }
    }
    if (parsed.origin === 'https://accounts.google.com') {
      return {
        ok: false,
        status: 'login',
        message: 'Geminiのログインを確認してください。「Geminiに接続」でログインしてください。',
      };
    }
    if (isGeminiAppUrl(url)) {
      return 'trusted';
    }
    // Non-Gemini origin: only terminal once the page finished loading.
    // Loading states (null above) keep waiting.
    return {
      ok: false,
      status: 'error',
      message: 'Geminiページに接続できません。「Geminiに接続」で状態を確認してください。',
      retryable: false,
    };
  }

  async function pingUntilAvailable(tabId, deadline) {
    while (Date.now() < deadline) {
      // Inspect the tab URL before each ping so a redirect (e.g. the Google
      // confirmation page, where no content script exists) is reported
      // immediately instead of pinging until the deadline.
      var tab;
      try {
        tab = await chrome.tabs.get(tabId);
      } catch (e) {
        // Tab lookup failure: treat as loading state and keep waiting.
        tab = null;
      }
      var remaining = deadline - Date.now();
      if (remaining <= 0) return { ok: false };
      var classification = classifyPingUrl(tab && tab.url);
      if (classification && classification !== 'trusted') {
        return classification;
      }
      if (classification === 'trusted') {
        var result = await pingOnce(tabId);
        if (result.ok) return { ok: true };
        if (result.fatal) return { ok: false };
        remaining = deadline - Date.now();
        if (remaining <= 0) return { ok: false };
      }
      // Loading state, trusted URL without a receiver yet, or a non-fatal
      // ping failure: bounded sleep, then re-check.
      var delay = Math.min(PING_INTERVAL_MS, remaining);
      await new Promise(function (resolve) { setTimeout(resolve, delay); });
    }
    return { ok: false };
  }

  // Close ONLY the owned window. Never closes any other window.
  // Returns true only when the window is confirmed gone (removal succeeded,
  // or windows.get reports the known missing-window wording); any other
  // failure returns false so cleanup preserves the session record.
  async function closeOwnedWindow(windowId) {
    if (!isValidNumericId(windowId)) return false;
    try {
      await chrome.windows.remove(windowId);
      return true;
    } catch (e) {
      // Window may already be gone; confirm with windows.get.
      try {
        await chrome.windows.get(windowId);
        // Window still exists and removal failed.
        return false;
      } catch (e2) {
        return isMissingWindowError(e2);
      }
    }
  }

  // Cleanup: unregister managed tab, close owned window; on successful close
  // remove session record and alarm. If close fails, leave session record
  // and alarm intact (sweep will handle it later).
  async function cleanupOwnedWindow(windowId, tabId, key, alarmCreated) {
    if (tabId !== null && tabId !== undefined) {
      try {
        await globalThis.YDGemini.unregisterManagedTab(tabId);
      } catch (e) { /* guard cleanup failures */ }
    }
    var closed = await closeOwnedWindow(windowId);
    if (closed) {
      try {
        await chrome.storage.session.remove(key);
      } catch (e) { /* guard cleanup failures */ }
      if (alarmCreated) {
        try {
          await chrome.alarms.clear(ALARM_PREFIX + windowId);
        } catch (e) { /* guard cleanup failures */ }
      }
    } else if (key) {
      // Close failed: leave session record intact and re-schedule the
      // matching one-shot alarm so retry can happen after the failed close.
      try {
        await chrome.alarms.create(ALARM_PREFIX + windowId, { when: Date.now() + 60000 });
      } catch (e) { /* guard cleanup failures */ }
    }
    // If close failed: leave session record intact.
    return closed;
  }

  // ---------------------------------------------------------------------------
  // Core run logic.
  // ---------------------------------------------------------------------------

  // Runs the whole session for one popup window. createPromise is the
  // windows.create promise handed in by run(); it may resolve after the
  // deadline, in which case the created window must be closed immediately
  // and nothing may be sent, stored, or pinged with it.
  async function runInner(request, deadline, createPromise, state) {
    var windowId = null;
    var tabId = null;
    var alarmCreated = false;
    var dispatched = false;
    var key = null;

    // 1. Open restricted temporary Gemini popup, minimized and unfocused.
    var popup;
    try {
      popup = await createPromise;
    } catch (e) {
      return {
        requestId: request.requestId,
        videoId: request.videoId,
        status: 'error',
        message: 'popup creation failed',
        retryable: true,
      };
    }

    // Record the window id immediately after creation so the timeout
    // handler knows which window to close even while windows.update hangs.
    windowId = popup.id;
    state.windowId = windowId;
    key = sessionKey(windowId);

    // Late create: the deadline passed while windows.create was in flight.
    // Close the window this code created; never send, store, or ping with it.
    if (state.timedOut) {
      await closeOwnedWindow(popup.id);
      return {
        requestId: request.requestId,
        videoId: request.videoId,
        status: 'error',
        message: 'overall timeout',
        retryable: true,
      };
    }

    // Ensure the window is minimized. On Wayland, an immediate
    // windows.update does not minimize; the update succeeds only after the
    // window has existed for at least ~250ms. So: wait at least 250ms after
    // creation (bounded by the deadline), then update, then confirm via
    // windows.get; if the state is not minimized, wait 250ms and repeat
    // until minimized or the deadline passes. A windows.update rejection is
    // fatal (close the popup); a windows.get failure is fatal (close).
    // Nothing is dispatched unless the window is confirmed minimized.
    var minimized = false;
    try {
      // Wait at least 250ms after creation before the first attempt,
      // clamped to the remaining time so we never sleep past the deadline.
      var firstDelay = Math.min(250, Math.max(0, deadline - Date.now()));
      await new Promise(function (resolve) { setTimeout(resolve, firstDelay); });
      if (state.timedOut || Date.now() >= deadline) {
        await closeOwnedWindow(windowId);
        return {
          requestId: request.requestId,
          videoId: request.videoId,
          status: 'error',
          message: 'overall timeout',
          retryable: true,
        };
      }
      while (true) {
        await chrome.windows.update(popup.id, { state: 'minimized' });
        if (state.timedOut || Date.now() >= deadline) {
          await closeOwnedWindow(windowId);
          return {
            requestId: request.requestId,
            videoId: request.videoId,
            status: 'error',
            message: 'overall timeout',
            retryable: true,
          };
        }
        var win = await chrome.windows.get(popup.id);
        if (state.timedOut || Date.now() >= deadline) {
          await closeOwnedWindow(windowId);
          return {
            requestId: request.requestId,
            videoId: request.videoId,
            status: 'error',
            message: 'overall timeout',
            retryable: true,
          };
        }
        if (win && win.state === 'minimized') {
          minimized = true;
          break;
        }
        // Not minimized yet: wait 250ms (bounded by the deadline) and retry.
        var retryDelay = Math.min(250, Math.max(0, deadline - Date.now()));
        await new Promise(function (resolve) { setTimeout(resolve, retryDelay); });
        if (state.timedOut || Date.now() >= deadline) {
          await closeOwnedWindow(windowId);
          return {
            requestId: request.requestId,
            videoId: request.videoId,
            status: 'error',
            message: 'overall timeout',
            retryable: true,
          };
        }
      }
    } catch (e) {
      // windows.update rejection is fatal; windows.get failure is fatal.
      // Close the popup; never dispatch.
      await closeOwnedWindow(popup.id);
      return {
        requestId: request.requestId,
        videoId: request.videoId,
        status: 'error',
        message: 'popup minimize failed',
        retryable: true,
      };
    }

    // Minimize never confirmed before the deadline: close, never dispatch.
    if (!minimized) {
      await closeOwnedWindow(windowId);
      return {
        requestId: request.requestId,
        videoId: request.videoId,
        status: 'error',
        message: 'overall timeout',
        retryable: true,
      };
    }

    // Deadline guard immediately after windows.update: a late success must
    // never reach tab lookup, storage, alarm creation, or dispatch.
    if (state.timedOut || Date.now() >= deadline) {
      await closeOwnedWindow(windowId);
      return {
        requestId: request.requestId,
        videoId: request.videoId,
        status: 'error',
        message: 'overall timeout',
        retryable: true,
      };
    }

    // 2. Get tabId from popup.tabs[0].id.
    if (popup.tabs && popup.tabs.length > 0) {
      tabId = popup.tabs[0].id;
    }
    if (tabId === undefined || tabId === null) {
      // No tab in popup: close only the new window, do not send.
      await closeOwnedWindow(windowId);
      return {
        requestId: request.requestId,
        videoId: request.videoId,
        status: 'error',
        message: 'popup tab unavailable',
        retryable: true,
      };
    }

    // Deadline guard after every await.
    if (state.timedOut || Date.now() >= deadline) {
      await closeOwnedWindow(windowId);
      return {
        requestId: request.requestId,
        videoId: request.videoId,
        status: 'error',
        message: 'overall timeout',
        retryable: true,
      };
    }

    // 3. Register as managed only for the window this run owns.
    try {
      await globalThis.YDGemini.registerManagedTab(tabId);
    } catch (e) {
      await closeOwnedWindow(windowId);
      return {
        requestId: request.requestId,
        videoId: request.videoId,
        status: 'error',
        message: 'managed tab registration failed',
        retryable: true,
      };
    }

    // Deadline guard immediately after managed tab registration: a late
    // success must never reach storage, alarm creation, or dispatch.
    if (state.timedOut || Date.now() >= deadline) {
      await cleanupOwnedWindow(windowId, tabId, key, alarmCreated);
      return {
        requestId: request.requestId,
        videoId: request.videoId,
        status: 'error',
        message: 'overall timeout',
        retryable: true,
      };
    }

    // 4. Persist {windowId, tabId, deadline} under a unique scoped key and
    //    create the expiry alarm. Both must succeed before dispatch; on
    //    failure, do not send and close only the new window. The record is
    //    keyed by the owned window id, so the sweep can never target a
    //    window this code does not own.
    var record = { windowId: windowId, tabId: tabId, deadline: deadline };
    try {
      var obj = {};
      obj[key] = record;
      await chrome.storage.session.set(obj);
    } catch (e) {
      await cleanupOwnedWindow(windowId, tabId, key, alarmCreated);
      return {
        requestId: request.requestId,
        videoId: request.videoId,
        status: 'error',
        message: 'session persistence failed',
        retryable: true,
      };
    }

    // Deadline guard immediately after storage persistence and before
    // alarms.create: never create an alarm after the deadline.
    if (state.timedOut || Date.now() >= deadline) {
      await cleanupOwnedWindow(windowId, tabId, key, alarmCreated);
      return {
        requestId: request.requestId,
        videoId: request.videoId,
        status: 'error',
        message: 'overall timeout',
        retryable: true,
      };
    }

    try {
      await chrome.alarms.create(ALARM_PREFIX + windowId, { when: deadline });
      alarmCreated = true;
    } catch (e) {
      await cleanupOwnedWindow(windowId, tabId, key, alarmCreated);
      return {
        requestId: request.requestId,
        videoId: request.videoId,
        status: 'error',
        message: 'alarm creation failed',
        retryable: true,
      };
    }

    if (state.timedOut || Date.now() >= deadline) {
      await cleanupOwnedWindow(windowId, tabId, key, alarmCreated);
      return {
        requestId: request.requestId,
        videoId: request.videoId,
        status: 'error',
        message: 'overall timeout',
        retryable: true,
      };
    }

    // 5. Preflight ping: inspect the tab URL before each ping, then poll the
    //    top frame until available within deadline. Only receiver-not-found
    //    errors are retried. A redirect to the Google confirmation page,
    //    accounts.google.com, or any other non-Gemini origin after load is
    //    terminal: the owned window is cleaned up and no run is sent.
    var pingResult = await pingUntilAvailable(tabId, deadline);
    if (!pingResult.ok) {
      await cleanupOwnedWindow(windowId, tabId, key, alarmCreated);
      if (pingResult.status) {
        return {
          requestId: request.requestId,
          videoId: request.videoId,
          status: pingResult.status,
          message: pingResult.message,
          retryable: pingResult.retryable === true,
        };
      }
      return {
        requestId: request.requestId,
        videoId: request.videoId,
        status: 'error',
        message: 'gemini frame not available before deadline',
        retryable: true,
      };
    }

    if (state.timedOut || Date.now() >= deadline) {
      await cleanupOwnedWindow(windowId, tabId, key, alarmCreated);
      return {
        requestId: request.requestId,
        videoId: request.videoId,
        status: 'error',
        message: 'overall timeout',
        retryable: true,
      };
    }

    // Critical ordering: validate the tab's origin and app path AFTER ping
    // and deadline guard, so a popup that navigated away is closed without
    // sending.
    var initialTab;
    try {
      initialTab = await chrome.tabs.get(tabId);
    } catch (e) {
      await cleanupOwnedWindow(windowId, tabId, key, alarmCreated);
      return {
        requestId: request.requestId,
        videoId: request.videoId,
        status: 'error',
        message: 'tab lookup failed',
        retryable: true,
      };
    }

    // Deadline check after tabs.get resolves and before sending.
    if (state.timedOut || Date.now() >= deadline) {
      await cleanupOwnedWindow(windowId, tabId, key, alarmCreated);
      return {
        requestId: request.requestId,
        videoId: request.videoId,
        status: 'error',
        message: 'overall timeout',
        retryable: true,
      };
    }

    if (!initialTab || !isGeminiAppUrl(initialTab.url) ||
        (request.restoreUrl && initialTab.url !== request.restoreUrl)) {
      await cleanupOwnedWindow(windowId, tabId, key, alarmCreated);
      return {
        requestId: request.requestId,
        videoId: request.videoId,
        status: 'error',
        message: 'tab url not a trusted gemini app url',
        retryable: true,
      };
    }

    // 6. Send exactly once. Never retry this call, even on disconnection
    //    or timeout. After dispatch, the session is never retryable: the
    //    Gemini page may already be processing the request.
    dispatched = true;
    state.dispatched = true;

    var response;
    try {
      response = await chrome.tabs.sendMessage(tabId, {
        type: request.restoreUrl ? 'yd:gemini-read' : 'yd:gemini-run',
        requestId: request.requestId,
        videoId: request.videoId,
        title: request.title,
        prompt: request.prompt,
        ...(request.restoreUrl ? { originalText: request.originalText, restoreUrl: request.restoreUrl } : {}),
      }, { frameId: 0 });
    } catch (e) {
      // Disconnection / failure: never retry.
      await cleanupOwnedWindow(windowId, tabId, key, alarmCreated);
      return {
        requestId: request.requestId,
        videoId: request.videoId,
        status: 'error',
        message: 'run send failed: ' + (e && e.message ? e.message : 'unknown'),
        retryable: false,
      };
    }

    // 7. Validate response.
    var validated = null;
    if (!response || typeof response !== 'object') {
      validated = {
        requestId: request.requestId,
        videoId: request.videoId,
        status: 'error',
        message: 'invalid response',
        retryable: false,
      };
    } else if (response.requestId !== request.requestId || response.videoId !== request.videoId) {
      validated = {
        requestId: request.requestId,
        videoId: request.videoId,
        status: 'error',
        message: 'response identity mismatch',
        retryable: false,
      };
    } else if (response.status === 'login') {
      validated = {
        requestId: request.requestId,
        videoId: request.videoId,
        status: 'login',
        message: typeof response.message === 'string' ? response.message : 'login required',
        retryable: false,
      };
    } else if (response.status === 'error') {
      validated = {
        requestId: request.requestId,
        videoId: request.videoId,
        status: 'error',
        message: typeof response.message === 'string' ? response.message : 'gemini error',
        retryable: false,
      };
    } else if (response.status !== 'ok') {
      validated = {
        requestId: request.requestId,
        videoId: request.videoId,
        status: 'error',
        message: 'unexpected status',
        retryable: false,
      };
    } else if (typeof response.text !== 'string' || response.text.length < 1 || response.text.length > 30000) {
      validated = {
        requestId: request.requestId,
        videoId: request.videoId,
        status: 'error',
        message: 'missing text in ok response',
        retryable: false,
      };
    } else {
      // Require URL origin https://gemini.google.com and pathname /app,
      // /app/..., /u/<digits>/app, or a conversation path below those before
      // returning URL. If URL invalid, return error; never return an
      // untrusted URL.
      var tab;
      try {
        tab = await chrome.tabs.get(tabId);
      } catch (e) {
        validated = {
          requestId: request.requestId,
          videoId: request.videoId,
          status: 'error',
          message: 'tab lookup failed',
          retryable: false,
        };
      }
      if (!validated && (!tab || !isGeminiAppUrl(tab.url) ||
          (request.restoreUrl && tab.url !== request.restoreUrl))) {
        validated = {
          requestId: request.requestId,
          videoId: request.videoId,
          status: 'error',
          message: 'tab url not a trusted gemini app url',
          retryable: false,
        };
      }
      if (!validated) {
        validated = {
          requestId: request.requestId,
          videoId: request.videoId,
          status: 'ok',
          text: response.text,
          formatVersion: response.formatVersion === 2 ? 2 : 0,
          url: tab.url,
        };
      }
    }

    // 8. Cleanup the owned window; we have the response.
    await cleanupOwnedWindow(windowId, tabId, key, alarmCreated);

    return validated;
  }

  // Overall cap via Promise.race timeout. If windows.create finishes after
  // the timeout, asynchronously close that late window. No other window
  // may be closed.
  function run(request, timeoutMs) {
    var info = (request && typeof request === 'object') ? request : null;

    // Supplied timeout, clamped to the overall cap; invalid values rejected.
    var timeout = timeoutMs;
    if (typeof timeout !== 'number' || !Number.isFinite(timeout) || timeout <= 0) {
      return Promise.resolve({
        requestId: info ? info.requestId : null,
        videoId: info ? info.videoId : null,
        status: 'error',
        message: 'invalid timeout',
        retryable: false,
      });
    }
    var cap = Math.min(timeout, OVERALL_CAP_MS);

    if (!validateRequest(request)) {
      return Promise.resolve({
        requestId: info ? info.requestId : null,
        videoId: info ? info.videoId : null,
        status: 'error',
        message: 'invalid request',
        retryable: false,
      });
    }

    // One run at a time: a second run is refused while the previous run is
    // unresolved, including its delayed-create cleanup.
    if (activeJob) {
      return Promise.resolve({
        requestId: info ? info.requestId : null,
        videoId: info ? info.videoId : null,
        status: 'error',
        message: 'another run is in progress',
        retryable: true,
      });
    }

    var deadline = Date.now() + cap;

    // Tracked create promise: runInner awaits it even after the deadline,
    // and closes the window it created without sending anything.
    var createPromise = chrome.windows.create({
      url: request.restoreUrl || 'https://gemini.google.com/app',
      type: 'popup',
      state: 'minimized',
      focused: false,
    });

    var state = { windowId: null, dispatched: false, timedOut: false };

    var corePromise = runInner(request, deadline, createPromise, state);

    var timeoutId;
    var timeoutPromise = new Promise(function (resolve) {
      timeoutId = setTimeout(function () {
        state.timedOut = true;
        resolve({
          requestId: request.requestId,
          videoId: request.videoId,
          status: 'error',
          message: 'overall timeout',
          // Once the request has been dispatched, the Gemini page may be
          // processing it; a timeout after dispatch is never retryable.
          retryable: state.dispatched ? false : true,
        });
      }, cap);
    });

    var raced = Promise.race([corePromise, timeoutPromise]);

    var settled = raced.then(function (result) {
      clearTimeout(timeoutId);
      // Only a timeout race forces the early close; a normal runInner
      // performs its own cleanup once. closeOwnedWindow is idempotent, so
      // the timeout close is a no-op once the window is confirmed gone.
      if (state.timedOut && state.windowId !== null) {
        closeOwnedWindow(state.windowId).catch(function () { /* guard */ });
      }
      return result;
    });

    // Hold the activeJob lock until the raced session settles (core OR
    // timeout), so a timeout safely unlocks even when the API never
    // resolves. The caller observes the deadline via settled, while
    // corePromise keeps running separately: its continuation checks
    // timedOut and cleans only its own window on late completion.
    // corePromise is fully handled (runInner never rejects and the create
    // promise is consumed by runInner), so no unhandled rejections remain.
    activeJob = settled;
    settled.then(function () {
      if (activeJob === settled) activeJob = null;
    }, function () {
      if (activeJob === settled) activeJob = null;
    });

    return settled;
  }

  // Publish the public interface.
  globalThis.YDGeminiFrame = { run: run };
})();
