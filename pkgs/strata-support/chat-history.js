// Persistent conversations for the local Strata UI. Loaded after upstream app.js.
// The small app.js integration calls changed() at turn start, during streaming,
// and at completion. A write-ahead IndexedDB copy survives temporary server loss.
"use strict";
(() => {
  const API = "chat-history", ACTIVE = "strata.history.active", RECOVERY = "strata.history.recovery";
  // LAN HTTP does not expose randomUUID or SubtleCrypto. getRandomValues is
  // available there and keeps IDs random without weakening history recovery.
  function uuid() {
    if (typeof crypto.randomUUID === "function") return crypto.randomUUID();
    const bytes = crypto.getRandomValues(new Uint8Array(16));
    bytes[6] = (bytes[6] & 15) | 64; bytes[8] = (bytes[8] & 63) | 128;
    const hex = [...bytes].map(value => value.toString(16).padStart(2, "0")).join("");
    return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`;
  }
  const clientId = uuid(), recoveryKey = RECOVERY + "." + clientId;
  const records = new Map(), summaries = new Map();
  let active = null, db = null, initialized = false, locked = true, generating = false;
  let timer = 0, maxTimer = 0, queue = Promise.resolve(), localQueue = Promise.resolve();
  let sequence = 0, saveError = "", localError = "", networkError = "", lastToast = "", retrying = false;
  const clone = value => JSON.parse(JSON.stringify(value));
  const sameContent = (a, b) => a.title === b.title && (a.workspace ?? null) === (b.workspace ?? null) &&
    JSON.stringify(a.messages) === JSON.stringify(b.messages);
  const byId = id => document.getElementById(id);
  const touchInput = () => matchMedia("(hover: none) and (pointer: coarse)").matches;
  function focusComposer() { if (!touchInput()) byId("input").focus(); }
  const safeGet = key => { try { return localStorage.getItem(key); } catch (_) { return null; } };
  const safeSet = (key, value) => { try { localStorage.setItem(key, value); return true; } catch (_) { return false; } };
  const safeRemove = key => { try { localStorage.removeItem(key); } catch (_) {} };
  const titleFor = list => (list.find(m => m.role === "user")?.text || "新しいチャット").replace(/\s+/g, " ").trim().slice(0, 72) || "新しいチャット";
  const summarize = record => ({...record, messages: undefined,
    message_count: record.messages?.length || record.message_count || 0,
    preview: (record.messages?.find(m => m.role === "user")?.text || record.preview || "").slice(0, 180)});

  const panel = document.createElement("aside");
  panel.id = "history-panel";
  panel.className = "history-panel";
  panel.setAttribute("aria-label", "チャット履歴");
  panel.innerHTML = `<div class="history-heading"><strong>チャット履歴</strong><button type="button" class="st-btn st-btn--icon" id="history-close" aria-label="履歴を閉じる">×</button></div>
    <button type="button" class="st-btn st-btn--primary" id="history-new">＋ 新しいチャット</button>
    <label class="history-search-label" for="history-search">履歴を検索</label><input id="history-search" type="search" placeholder="タイトル・最初のメッセージ" autocomplete="off">
    <div id="history-list" class="history-list" role="list" aria-label="保存されたチャット"></div>
    <div class="history-footer">履歴はこの PC に自動保存されます。<br>削除するまで保持されます。</div>`;
  const view = byId("view-chat"), content = document.createElement("div");
  content.className = "history-content";
  while (view.firstChild) content.appendChild(view.firstChild);
  view.append(panel, content);
  const status = document.createElement("div");
  status.className = "history-current";
  status.innerHTML = `<span id="history-current-title">新しいチャット</span><span id="history-status" role="status" aria-live="polite">履歴を読み込み中…</span><button type="button" id="history-retry" class="st-btn st-btn--secondary" hidden>再試行</button>`;
  content.prepend(status);
  const toggle = document.createElement("button");
  toggle.id = "history-toggle";
  toggle.type = "button";
  toggle.className = "st-btn st-btn--secondary";
  toggle.textContent = "履歴";
  toggle.setAttribute("aria-controls", "history-panel");
  document.querySelector(".st-header__brand").after(toggle);
  const scrim = document.createElement("button");
  scrim.className = "history-scrim";
  scrim.type = "button";
  scrim.setAttribute("aria-label", "履歴を閉じる");
  view.appendChild(scrim);
  function openPanel(open) {
    view.dataset.historyOpen = String(open);
    toggle.setAttribute("aria-expanded", String(open));
    panel.inert = !open;
  }
  openPanel(matchMedia("(min-width: 1000px)").matches);
  toggle.onclick = () => openPanel(view.dataset.historyOpen !== "true");
  byId("history-close").onclick = scrim.onclick = () => openPanel(false);
  byId("history-search").oninput = renderList;
  document.addEventListener("keydown", e => { if (e.key === "Escape") openPanel(false); });

  function notice(message) {
    if (message !== lastToast) { toast("warn", "履歴の保存", message, 9000); lastToast = message; }
  }
  function refreshStatus() {
    const dirty = [...records.values()].some(r => r.dirty);
    const error = saveError || networkError || localError;
    byId("history-current-title").textContent = active?.title || "新しいチャット";
    byId("history-status").textContent = !initialized ? "履歴を読み込み中…" : error || (dirty ? "保存中…" : active?.revision ? "この PC に保存済み" : "会話は自動保存されます");
    status.dataset.warning = String(!!error);
    byId("history-retry").hidden = !error;
    toggle.title = error || "過去の会話を開く";
  }
  function controls() {
    const disabled = locked || generating;
    if (window.strataHistory) window.strataHistory.ready = initialized && !locked;
    byId("history-new").disabled = byId("new-btn").disabled = disabled;
    for (const button of panel.querySelectorAll("[data-history-action]")) button.disabled = disabled;
    byId("input").disabled = locked;
    byId("send-btn").disabled = disabled;
    byId("attach-btn").disabled = locked;
    window.strataWorkspace?.busy(disabled);
    window.strataModels?.syncControls();
  }
  function renderList() {
    const query = byId("history-search").value.toLocaleLowerCase();
    const merged = new Map(summaries);
    for (const record of records.values()) merged.set(record.id, summarize(record));
    const list = [...merged.values()].filter(r => (r.title + " " + (r.preview || "")).toLocaleLowerCase().includes(query))
      .sort((a, b) => b.updated_at - a.updated_at);
    byId("history-list").replaceChildren();
    if (!list.length) {
      const empty = document.createElement("p");
      empty.className = "history-empty";
      empty.textContent = query ? "一致する履歴はありません" : initialized ? "会話を始めると、ここに保存されます。" : "読み込み中…";
      byId("history-list").appendChild(empty);
    }
    for (const record of list) {
      const row = document.createElement("div");
      row.className = "history-item";
      row.setAttribute("role", "listitem");
      row.dataset.active = String(record.id === active?.id);
      const button = document.createElement("button");
      button.type = "button";
      button.className = "history-item-open";
      button.dataset.historyAction = "open";
      button.dataset.chatId = record.id;
      button.setAttribute("aria-current", record.id === active?.id ? "true" : "false");
      const title = document.createElement("span"), date = document.createElement("span");
      title.className = "history-item-title";
      title.textContent = record.title;
      date.className = "history-item-date";
      date.textContent = `${new Date(record.updated_at).toLocaleString("ja-JP", {month: "numeric", day: "numeric", hour: "2-digit", minute: "2-digit"})} · ${record.message_count} 件${record.dirty ? " · 未同期" : ""}`;
      button.append(title, date);
      button.onclick = () => switchChat(record.id);
      const actions = document.createElement("div");
      actions.className = "history-item-actions";
      for (const [label, action, handler] of [["名前を変更", "rename", renameChat], ["削除", "delete", deleteChat]]) {
        const actionButton = document.createElement("button");
        actionButton.type = "button";
        actionButton.className = "history-action";
        actionButton.textContent = label;
        actionButton.setAttribute("aria-label", `${record.title}：${label}`);
        actionButton.dataset.historyAction = action;
        actionButton.onclick = () => handler(record.id);
        actions.appendChild(actionButton);
      }
      row.append(button, actions);
      byId("history-list").appendChild(row);
    }
    controls();
    refreshStatus();
  }

  function openDB() {
    return new Promise((resolve, reject) => {
      const request = indexedDB.open("strata-chat-history", 2);
      request.onupgradeneeded = () => {
        if (!request.result.objectStoreNames.contains("conversations")) request.result.createObjectStore("conversations", {keyPath: "id"});
        if (!request.result.objectStoreNames.contains("pending")) request.result.createObjectStore("pending", {keyPath: "_pendingKey"});
      };
      request.onsuccess = () => { request.result.onversionchange = () => request.result.close(); resolve(request.result); };
      request.onerror = () => reject(request.error);
      request.onblocked = () => reject(new Error("ブラウザーの履歴データベースがロックされています"));
    });
  }
  function localOperation(mode, operation, storeName = "conversations") {
    return new Promise((resolve, reject) => {
      if (!db) { reject(new Error("ブラウザー内の復旧用保存を利用できません")); return; }
      const transaction = db.transaction(storeName, mode);
      const request = operation(transaction.objectStore(storeName));
      transaction.oncomplete = () => resolve(request.result);
      transaction.onerror = transaction.onabort = () => reject(transaction.error || request.error || new Error("ブラウザー内の保存に失敗しました"));
    });
  }
  function pendingWrite(snapshot) {
    return new Promise((resolve, reject) => {
      if (!db) { reject(new Error("復旧用データベースがありません")); return; }
      const transaction = db.transaction("pending", "readwrite"), pending = transaction.objectStore("pending");
      const request = pending.get(snapshot._pendingKey);
      request.onsuccess = () => {
        // Another live tab may still own a recovered outbox. Never replay an
        // older snapshot over fragments that tab has written in the meantime.
        if (!request.result || request.result.updated_at <= snapshot.updated_at) pending.put(snapshot);
      };
      transaction.oncomplete = () => resolve();
      transaction.onerror = transaction.onabort = () => reject(transaction.error || request.error);
    });
  }
  function removeAcknowledgedPending(snapshot) {
    if (!snapshot?._pendingKey) return Promise.resolve();
    return new Promise((resolve, reject) => {
      if (!db) { reject(new Error("復旧用データベースがありません")); return; }
      const transaction = db.transaction("pending", "readwrite"), pending = transaction.objectStore("pending");
      const request = pending.get(snapshot._pendingKey);
      request.onsuccess = () => {
        const existing = request.result;
        if (existing && existing.updated_at <= snapshot.updated_at && sameContent(existing, snapshot)) pending.delete(snapshot._pendingKey);
      };
      transaction.oncomplete = () => resolve();
      transaction.onerror = transaction.onabort = () => reject(transaction.error || request.error);
    });
  }
  function cache(record, acknowledged = null, superseded = null) {
    if (record.dirty && !record._pendingKey) record._pendingKey = record.id + ":" + clientId;
    const snapshot = clone(record);
    localQueue = localQueue.catch(() => {}).then(async () => {
      try {
        if (snapshot.dirty) await pendingWrite(snapshot);
        else {
          await localOperation("readwrite", store => store.put(snapshot));
          if (acknowledged) await removeAcknowledgedPending(acknowledged);
        }
        if (superseded) await removeAcknowledgedPending(superseded);
        const current = records.get(snapshot.id);
        if (current && current._seq === snapshot._seq) current._localSaved = true;
        localError = "";
        return true;
      } catch (_) {
        localError = "ブラウザーの復旧用保存に失敗しました。PC への保存状態を確認してください。";
        refreshStatus();
        return false;
      }
    });
    return localQueue;
  }
  async function request(path = "", options = {}) {
    const controller = new AbortController();
    const timeout = setTimeout(() => controller.abort(), 15000);
    try {
      const response = await fetch(API + path, {...options, headers: headers(true), signal: controller.signal, cache: "no-store"});
      const data = await response.json();
      if (!response.ok) {
        const error = new Error(data.error?.message || `HTTP ${response.status}`);
        error.status = response.status;
        error.current = data.current;
        throw error;
      }
      return data;
    } finally { clearTimeout(timeout); }
  }
  function remember(record) {
    records.set(record.id, record);
    summaries.set(record.id, summarize(record));
    if (active?.id === record.id) active = record;
  }
  function blank() {
    active = {id: uuid(), title: "新しいチャット", messages: [], workspace: null, revision: 0, created_at: Date.now(), updated_at: Date.now(), dirty: false};
    safeSet(ACTIVE, active.id);
    messages = [];
    window.strataContext?.restore(messages);
    window.strataWorkspace?.restore(active.workspace);
    window.strataSystemProfile?.refresh();
    renderChat();
    renderList();
  }
  function messageSnapshot() {
    const snapshot = clone(messages);
    if (generating && snapshot.at(-1)?.role === "assistant") snapshot.at(-1)._historyStreaming = true;
    return snapshot;
  }
  function stage(force = false) {
    clearTimeout(timer); clearTimeout(maxTimer); timer = maxTimer = 0;
    if (!initialized || !active || (!messages.length && !active.workspace && !active.revision && !active.dirty)) return null;
    const snapshot = messageSnapshot();
    // Merely viewing, hiding, or leaving a chat must not advance its revision:
    // another tab may still be working from that revision. Folder changes force
    // a new snapshot because the setter already placed the choice on active.
    if (!force && JSON.stringify(snapshot) === JSON.stringify(active.messages)) {
      if (active.dirty) { enqueue(active.id); return active.id; }
      return null;
    }
    const superseded = active.dirty && active._pendingKey && active._pendingKey !== active.id + ":" + clientId ? clone(active) : null;
    const record = {...active, messages: snapshot, dirty: true, _seq: ++sequence, _localSaved: false,
      _pendingKey: active.id + ":" + clientId, updated_at: Date.now()};
    if (!record._renamed && (!record.revision || (!active.messages?.length && record.title === "新しいチャット"))) record.title = titleFor(record.messages);
    remember(record);
    cache(record, null, superseded);
    renderList();
    enqueue(record.id);
    return record.id;
  }
  function changed(immediate = false) {
    if (!initialized || locked) return;
    if (immediate || !generating) { stage(); return; }
    clearTimeout(timer);
    timer = setTimeout(stage, 650);
    if (!maxTimer) maxTimer = setTimeout(stage, 1800);
  }
  async function synchronize(id, conflicts = 0) {
    const record = records.get(id);
    if (!record?.dirty) return true;
    const snapshot = clone(record);
    try {
      const saved = await request("/" + id, {method: "PUT", body: JSON.stringify({title: snapshot.title, messages: snapshot.messages, workspace: snapshot.workspace ?? null, revision: snapshot.revision})});
      const current = records.get(id);
      if (!current) return true;
      const latest = current._seq === snapshot._seq ? {...saved, dirty: false, _seq: current._seq, _pendingKey: snapshot._pendingKey} : {...current, revision: saved.revision, created_at: saved.created_at};
      remember(latest);
      await cache(latest, snapshot);
      if (snapshot._pendingKey && snapshot._pendingKey !== latest._pendingKey) {
        await removeAcknowledgedPending(snapshot).catch(() => {});
      }
      saveError = networkError = "";
      lastToast = "";
      if (snapshot._migration) safeSet(snapshot._migration, "saved");
      clearEmergency(snapshot);
      renderList();
      if (latest.dirty) enqueue(id);
      return true;
    } catch (error) {
      if (error.status === 409 && conflicts < 3) {
        // An acknowledgement may have been lost after the server committed the write.
        if (error.current && sameContent(error.current, snapshot)) {
          const current = records.get(id);
          const latest = current?._seq === snapshot._seq ? {...error.current, dirty: false, _seq: current._seq, _pendingKey: snapshot._pendingKey} : {...current, revision: error.current.revision};
          remember(latest); await cache(latest, snapshot);
          if (snapshot._pendingKey && snapshot._pendingKey !== latest._pendingKey) {
            await removeAcknowledgedPending(snapshot).catch(() => {});
          }
          if (snapshot._migration) safeSet(snapshot._migration, "saved");
          clearEmergency(snapshot);
          if (latest.dirty) enqueue(id);
          renderList();
          return true;
        }
        const current = records.get(id) || snapshot;
        const copy = {...current, id: uuid(), revision: 0, title: current.title + "（競合したコピー）", _renamed: true, _seq: ++sequence, dirty: true, _localSaved: false};
        const wasActive = active?.id === id;
        // Repoint the active conversation before any asynchronous cache work;
        // streaming fragments arriving meanwhile must belong to the new copy.
        if (wasActive) { active = copy; safeSet(ACTIVE, copy.id); window.strataWorkspace?.restore(copy.workspace ?? null); }
        remember(copy);
        if (error.current) { remember({...error.current, dirty: false}); await cache(records.get(id)); }
        else { records.delete(id); summaries.delete(id); await localOperation("readwrite", store => store.delete(id)).catch(() => {}); }
        await cache(records.get(copy.id));
        notice("別のタブでの変更と重なったため、両方の会話を残しました。");
        return synchronize(copy.id, conflicts + 1);
      }
      saveError = error.status === 413 ? "履歴が保存上限を超えています。Markdown で書き出してください。" : "PC への保存を待機中です。接続が戻ると再試行します。";
      if (!records.get(id)?._localSaved) notice("履歴をまだ保存できていません。このページを閉じずに「再試行」を押してください。");
      refreshStatus();
      return false;
    }
  }
  function enqueue(id) {
    queue = queue.catch(() => {}).then(() => synchronize(id));
    return queue;
  }
  async function setWorkspace(path) {
    if (!initialized || locked || generating || !active) return false;
    if (path !== null && (typeof path !== "string" || !path.startsWith("/") || path.includes("\0") || path.length > 4096)) return false;
    if ((active.workspace ?? null) === path && !active.dirty) return true;
    locked = true; controls();
    try {
      active = {...active, workspace: path};
      window.strataWorkspace?.restore(path);
      const id = stage(true);
      if (id) await enqueue(id);
      // synchronize() may create a conflict copy, which now owns the selection.
      const saved = (active.workspace ?? null) === path && !active.dirty && !!active.revision;
      if (!saved) notice("作業フォルダーを PC にまだ保存できていません。接続を確認して再試行してください。");
      return saved;
    } finally { locked = false; controls(); refreshStatus(); }
  }
  async function archiveCurrent() {
    const id = stage();
    if (!id) return true;
    await localQueue;
    if (records.get(id)?._localSaved) return true;
    await enqueue(id);
    return !records.get(id)?.dirty;
  }
  async function fetchChat(id) {
    const local = records.get(id);
    if (local?.dirty) return local;
    try {
      const record = {...await request("/" + id), dirty: false};
      remember(record); await cache(record);
      networkError = "";
      return record;
    } catch (error) {
      if (error.status === 404) {
        records.delete(id); summaries.delete(id);
        await localOperation("readwrite", store => store.delete(id)).catch(() => {});
        throw error;
      }
      if (local) { networkError = "接続を確認できません。ブラウザー内の保存から復元しています。"; return local; }
      throw error;
    }
  }
  function dialog({title, text, value, destructive = false}) {
    return new Promise(resolve => {
      const element = document.createElement("dialog");
      element.className = "history-dialog";
      const heading = document.createElement("h2"), description = document.createElement("p"), form = document.createElement("form");
      heading.textContent = title; description.textContent = text;
      heading.id = "history-dialog-title";
      element.setAttribute("aria-labelledby", heading.id);
      form.method = "dialog";
      let input;
      if (value !== undefined) {
        input = document.createElement("input"); input.value = value; input.maxLength = 120; input.required = true;
        input.setAttribute("aria-label", "チャットの名前"); form.append(input);
      }
      const actions = document.createElement("div"); actions.className = "history-dialog-actions";
      const cancel = document.createElement("button"), ok = document.createElement("button");
      cancel.type = "button"; cancel.className = "st-btn st-btn--secondary"; cancel.textContent = "キャンセル";
      cancel.onclick = () => element.close("cancel");
      ok.type = "submit"; ok.className = "st-btn st-btn--primary"; ok.textContent = destructive ? "削除する" : "変更する";
      if (destructive) ok.classList.add("history-delete-confirm");
      actions.append(cancel, ok); form.append(actions);
      form.onsubmit = event => { event.preventDefault(); element.close("ok"); };
      element.append(heading, description, form); document.body.appendChild(element);
      element.onclose = () => { const result = element.returnValue === "ok" ? input ? input.value.trim() : true : null; element.remove(); resolve(result); };
      element.showModal();
      if (input) { input.focus(); input.select(); } else cancel.focus();
    });
  }
  async function canSwitch() {
    if (generating || locked) return false;
    if (byId("input").value.trim() || attachments.length) {
      return !!await dialog({title: "未送信の入力があります", text: "会話を切り替えると、未送信の文章と添付ファイルをクリアします。保存済みの会話は残ります。"});
    }
    return true;
  }
  function clearComposer() { byId("input").value = ""; attachments = []; renderAttachments(); autosize(); }
  function restoredMessages(record) {
    const restored = clone(record.messages);
    for (const message of restored) if (message._historyStreaming) {
      delete message._historyStreaming;
      message.stopped = true;
      message.meta = "中断した応答（途中まで保存済み）";
      for (const tool of message.tools || []) if (["writing", "running"].includes(tool.state)) tool.state = "skipped";
    }
    return restored;
  }
  async function newChat() {
    if (!await canSwitch()) return;
    if (generating || locked) return;
    locked = true; controls();
    try {
      if (!await archiveCurrent()) { notice("保存に失敗したため、現在の会話を開いたままにしています。"); return; }
      clearComposer(); blank();
      if (innerWidth < 1000) openPanel(false);
    } finally { locked = false; controls(); focusComposer(); }
  }
  async function switchChat(id) {
    if (id === active?.id || !await canSwitch()) return;
    if (generating || locked) return;
    locked = true; controls();
    try {
      if (!await archiveCurrent()) { notice("保存が完了するまで会話を切り替えられません。"); return; }
      active = await fetchChat(id);
      messages = restoredMessages(active);
      window.strataContext?.restore(messages);
      window.strataWorkspace?.restore(active.workspace ?? null);
      safeSet(ACTIVE, active.id);
      clearComposer(); renderChat();
      window.strataSystemProfile?.refresh();
      if (innerWidth < 1000) openPanel(false);
    } catch (_) { notice("この会話を読み込めませんでした。接続を確認して再試行してください。"); }
    finally { locked = false; renderList(); focusComposer(); }
  }
  async function renameChat(id) {
    if (generating || locked) return;
    const entry = records.get(id) || summaries.get(id);
    const title = await dialog({title: "チャットの名前を変更", text: "履歴に表示する名前を入力してください。", value: entry.title});
    if (!title || title === entry.title || generating || locked) return;
    locked = true; controls();
    try {
      await archiveCurrent();
      const record = await fetchChat(id);
      remember({...record, title, _renamed: true, dirty: true, _seq: ++sequence, _localSaved: false, updated_at: Date.now()});
      await cache(records.get(id)); await enqueue(id);
    } catch (_) { notice("名前を変更できませんでした。接続を確認してください。"); }
    finally { locked = false; renderList(); }
  }
  async function deleteChat(id) {
    if (generating || locked) return;
    const entry = records.get(id) || summaries.get(id);
    if (!await dialog({title: "このチャットを削除しますか？", text: `「${entry.title}」のメッセージと添付ファイルを履歴から削除します。この操作は取り消せません。`, destructive: true})) return;
    if (generating || locked) return;
    locked = true; controls();
    try {
      await archiveCurrent(); await queue;
      const record = await fetchChat(id);
      if (record.dirty) throw new Error("先に保存を完了してください");
      await request("/" + id, {method: "DELETE", body: JSON.stringify({revision: record.revision})});
      await localOperation("readwrite", store => store.delete(id)).catch(() => {});
      for (const pending of await localOperation("readonly", store => store.getAll(), "pending").catch(() => [])) {
        if (pending.id === id) await localOperation("readwrite", store => store.delete(pending._pendingKey), "pending").catch(() => {});
      }
      records.delete(id); summaries.delete(id);
      for (const key of emergencyKeys()) { try { if (JSON.parse(safeGet(key)).id === id) safeRemove(key); } catch (_) {} }
      if (active?.id === id) { clearComposer(); blank(); }
    } catch (_) { notice("削除できませんでした。未保存の変更や別のタブでの更新がある場合は、再読み込み後に確認してください。"); }
    finally { locked = false; renderList(); }
  }
  byId("new-btn").onclick = byId("history-new").onclick = newChat;
  byId("new-btn").title = "新しいチャット（現在の会話は履歴に保存）";
  byId("new-btn").setAttribute("aria-label", "新しいチャット");

  async function refreshIndex() {
    const result = await request();
    summaries.clear();
    for (const summary of result.chats) summaries.set(summary.id, summary);
    // Prune clean cached copies deleted in another browser; dirty copies are kept.
    for (const [id, record] of records) if (!record.dirty && !summaries.has(id)) {
      records.delete(id);
      await localOperation("readwrite", store => store.delete(id)).catch(() => {});
    }
    networkError = "";
  }
  async function retry() {
    if (retrying) return;
    retrying = true;
    try {
      if (!initialized) { await bootstrap(); return; }
      if (messages.length || active?.workspace || active?.dirty) stage();
      await localQueue;
      for (const record of [...records.values()]) if (record.dirty) await enqueue(record.id);
      try { await refreshIndex(); if (![...records.values()].some(r => r.dirty)) saveError = ""; }
      catch (_) { networkError = "履歴サーバーに接続できません。接続後に再試行します。"; }
      renderList();
    } catch (error) { notice(error.message || "履歴の再試行に失敗しました。"); }
    finally { retrying = false; }
  }
  byId("history-retry").onclick = retry;
  window.addEventListener("online", retry);
  setInterval(() => { if (initialized && !locked && (saveError || networkError)) retry(); }, 15000);

  function historyDigest(bytes) {
    // SHA-256 for legacy migration on LAN HTTP. The ID stays identical to
    // SubtleCrypto's result, so changing access URLs cannot duplicate a chat.
    const constants = [0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
      0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
      0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
      0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
      0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
      0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
      0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
      0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2];
    const hash = new Uint32Array([0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19]);
    const padded = new Uint8Array(Math.ceil((bytes.length + 9) / 64) * 64);
    padded.set(bytes); padded[bytes.length] = 128;
    const view = new DataView(padded.buffer), words = new Uint32Array(64);
    view.setUint32(padded.length - 8, Math.floor(bytes.length / 0x20000000));
    view.setUint32(padded.length - 4, bytes.length * 8);
    const rotate = (value, bits) => (value >>> bits) | (value << (32 - bits));
    for (let offset = 0; offset < padded.length; offset += 64) {
      for (let i = 0; i < 16; i++) words[i] = view.getUint32(offset + i * 4);
      for (let i = 16; i < 64; i++) {
        const x = words[i - 15], y = words[i - 2];
        words[i] = words[i - 16] + (rotate(x, 7) ^ rotate(x, 18) ^ (x >>> 3)) + words[i - 7] + (rotate(y, 17) ^ rotate(y, 19) ^ (y >>> 10));
      }
      let [a, b, c, d, e, f, g, h] = hash;
      for (let i = 0; i < 64; i++) {
        const first = (h + (rotate(e, 6) ^ rotate(e, 11) ^ rotate(e, 25)) + ((e & f) ^ (~e & g)) + constants[i] + words[i]) >>> 0;
        const second = ((rotate(a, 2) ^ rotate(a, 13) ^ rotate(a, 22)) + ((a & b) ^ (a & c) ^ (b & c))) >>> 0;
        h = g; g = f; f = e; e = (d + first) >>> 0; d = c; c = b; b = a; a = (first + second) >>> 0;
      }
      for (const [i, value] of [a, b, c, d, e, f, g, h].entries()) hash[i] += value;
    }
    const digest = new Uint8Array(32), result = new DataView(digest.buffer);
    for (let i = 0; i < 8; i++) result.setUint32(i * 4, hash[i]);
    return digest;
  }
  async function migrationRecord(list) {
    const bytes = new TextEncoder().encode(JSON.stringify(list));
    const digest = crypto.subtle?.digest ? new Uint8Array(await crypto.subtle.digest("SHA-256", bytes)) : historyDigest(bytes);
    digest[6] = (digest[6] & 15) | 80; digest[8] = (digest[8] & 63) | 128;
    const hex = [...digest.slice(0, 16)].map(v => v.toString(16).padStart(2, "0")).join("");
    const id = `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`;
    const marker = "strata.history.migrated." + id;
    if (safeGet(marker) === "saved") return null;
    return {id, title: titleFor(list), messages: clone(list), workspace: null, revision: 0, created_at: Date.now(), updated_at: Date.now(), dirty: true, _migration: marker, _seq: ++sequence};
  }
  function emergencyKeys() {
    try { return Object.keys(localStorage).filter(key => key === RECOVERY || key.startsWith(RECOVERY + ".")); }
    catch (_) { return []; }
  }
  function clearEmergency(record) {
    for (const key of emergencyKeys()) {
      try {
        const recovery = JSON.parse(safeGet(key));
        if ((recovery._pendingKey === record._pendingKey || (!recovery._pendingKey && recovery.id === record.id)) &&
            recovery.updated_at <= record.updated_at && sameContent(recovery, record)) safeRemove(key);
      } catch (_) {}
    }
  }
  async function restorePending(record) {
    // Every tab has its own outbox entry, so concurrent offline edits cannot
    // overwrite the only recovery copy before optimistic concurrency runs.
    const priorKey = record._pendingKey;
    const sameOutbox = [...records.values()].find(other => priorKey && other._pendingKey === priorKey);
    if (sameOutbox && sameOutbox.updated_at > record.updated_at) return;
    if (sameOutbox) { record.id = sameOutbox.id; record.revision = sameOutbox.revision; }
    const existing = records.get(record.id);
    if (existing?.dirty && existing._pendingKey !== priorKey) {
      if (sameContent(existing, record)) {
        if (priorKey) await removeAcknowledgedPending(record).catch(() => {});
        return;
      }
      record = {...record, id: uuid(), revision: 0, title: record.title + "（復旧したコピー）", _renamed: true};
    }
    record.dirty = true; record._seq = ++sequence;
    remember(record); await cache(record);
  }
  async function bootstrap() {
    const legacy = Array.isArray(messages) ? clone(messages) : [];
    const selected = safeGet(ACTIVE);
    let restored = null;
    try {
      db = await openDB();
      for (const record of await localOperation("readonly", store => store.getAll())) {
        record._localSaved = true;
        sequence = Math.max(sequence, record._seq || 0);
        remember(record);
      }
      for (const record of await localOperation("readonly", store => store.getAll(), "pending")) await restorePending(record);
    } catch (_) { localError = "ブラウザーの復旧用保存を利用できません。PC 側には保存できます。"; }
    for (const key of emergencyKeys()) {
      try {
        const record = JSON.parse(safeGet(key));
        if (record.id && Array.isArray(record.messages)) await restorePending(record);
      } catch (_) { notice("ブラウザーの復旧用データを読み込めませんでした。元データは残しています。"); }
    }
    try { await refreshIndex(); }
    catch (_) { networkError = "履歴サーバーに接続できません。ブラウザー内の保存を表示します。"; }
    if (legacy.length) {
      const migrated = await migrationRecord(legacy);
      if (migrated && !records.get(migrated.id)?.dirty) { remember(migrated); await cache(migrated); }
      if (migrated) { await enqueue(migrated.id); restored = records.get(migrated.id); }
    }
    for (const record of [...records.values()]) if (record.dirty) await enqueue(record.id);
    if (selected && (records.has(selected) || summaries.has(selected))) {
      try { restored = await fetchChat(selected); } catch (_) {}
    } else if (!restored && !selected && summaries.size) {
      const latest = [...summaries.values()].sort((a, b) => b.updated_at - a.updated_at)[0];
      try { restored = await fetchChat(latest.id); } catch (_) {}
    }
    initialized = true; locked = false;
    if (restored) { active = restored; messages = restoredMessages(restored); window.strataContext?.restore(messages); window.strataWorkspace?.restore(active.workspace ?? null); safeSet(ACTIVE, active.id); renderChat(); window.strataSystemProfile?.refresh(); }
    else blank();
    renderList();
    window.strataHistory.ready = true;
    window.strataHistoryBootResolve?.();
  }
  window.strataHistory = {ready: false, readyPromise: window.strataHistoryBoot, get currentId() { return active?.id || null; },
    get workspace() { return active?.workspace ?? null; }, setWorkspace,
    changed, busy(on) { generating = on; controls(); }, flush: archiveCurrent, retry};
  controls();
  // A final synchronous emergency copy covers the last streaming fragments while
  // the browser is closing. Normal saves use IndexedDB, including image payloads.
  window.addEventListener("pagehide", () => {
    if (!initialized || !active || (!messages.length && !active.workspace && !active.dirty)) return;
    const snapshot = messageSnapshot();
    if (!active.dirty && JSON.stringify(snapshot) === JSON.stringify(active.messages)) return;
    const recovery = {...active, messages: snapshot, dirty: true, _pendingKey: active.id + ":" + clientId, updated_at: Date.now()};
    if (!safeSet(recoveryKey, JSON.stringify(recovery))) localError = "終了時の復旧用保存に失敗しました。";
    cache(recovery);
  });
  document.addEventListener("visibilitychange", () => { if (document.hidden && initialized && (messages.length || active?.workspace || active?.dirty)) stage(); });
  bootstrap().catch(error => {
    networkError = "履歴の準備に失敗しました。「再試行」またはページの再読み込みを行ってください。";
    notice(error.message || networkError); refreshStatus();
  });
})();
