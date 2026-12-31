// One active model is shared by every chat and browser tab. Switching never
// reloads the page or changes the conversation, working folder, or draft.
"use strict";
(() => {
  const byId = id => document.getElementById(id);
  const toolbar = document.createElement("div");
  toolbar.className = "models-toolbar";
  toolbar.innerHTML = `<div class="models-selector"><button type="button" id="models-button" class="models-button" aria-haspopup="menu" aria-expanded="false" aria-controls="models-menu"><span class="models-brand">Strata</span><span id="models-current">確認中…</span><svg class="models-chevron" width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" aria-hidden="true"><path d="m6 9 6 6 6-6"/></svg></button>
    <div id="models-menu" class="models-menu" role="menu" aria-label="使用するモデル" hidden><div class="models-menu-heading" role="presentation">使用するモデル</div><div id="models-options" role="group" aria-label="モデル一覧"></div><button type="button" id="models-visibility" class="models-refresh" role="menuitem">モデルの表示設定</button><p id="models-menu-note" class="models-menu-note" role="presentation">この PC のすべてのチャットで共通です。会話と作業フォルダーはそのまま引き継ぎます。</p><button type="button" id="models-refresh" class="models-refresh" role="menuitem">状態を再確認</button></div></div>
    <button type="button" id="memory-release" class="models-memory" title="Strata モデルの RAM・VRAM を解放します。会話は保持され、次の送信時に自動的に再読み込みされます。解放はすべてのチャットに共通です。">RAM・VRAMを解放</button>
    <span id="models-status" class="models-status" role="status" aria-live="polite" aria-atomic="true">モデルを確認しています</span>`;
  (document.querySelector(".history-content") || byId("view-chat")).prepend(toolbar);
  const banner = document.createElement("div");
  banner.id = "models-error"; banner.className = "models-error";
  banner.setAttribute("role", "alert"); banner.hidden = true;
  toolbar.after(banner);
  const button = byId("models-button"), menu = byId("models-menu");
  const visibilityDialog = document.createElement("div");
  visibilityDialog.id = "models-visibility-dialog";
  visibilityDialog.className = "models-visibility-overlay";
  visibilityDialog.hidden = true;
  visibilityDialog.innerHTML = `<section class="models-visibility-panel" role="dialog" aria-modal="true" aria-labelledby="models-visibility-title" aria-describedby="models-visibility-help"><h2 id="models-visibility-title">モデルの表示設定</h2><p id="models-visibility-help">チェックしたモデルを一覧に表示します。変更は自動で保存され、この PC のアプリとブラウザーで共通です。使用中のモデルを非表示にしても会話は続けられます。</p><div id="models-visibility-options"></div><p id="models-visibility-error" role="alert" hidden></p><button type="button" id="models-visibility-close" class="models-memory">閉じる</button></section>`;
  document.body.appendChild(visibilityDialog);
  const descriptions = {
    muse_glimmer_iq3_s: "Meta Muse-Glimmer 1.5 30B · DFlash-2 · テキスト・画像入力 · Radeon 2枚（VM時は1枚）で推論",
    qwen4_enpitsu_ja: "日本語特化・テキスト・画像入力 · Radeon 2枚（VM時は1枚）で推論",
    qwen4_q4_k_s: "テキスト・画像入力 · Radeon 2枚（VM時は1枚）で推論",
  };
  let catalog = null, localBusy = false, posting = false, online = false, pendingTarget = null;
  let visibilityPosting = false, visibilitySignature = "";
  let lastAccentPalette = null;
  const ACCENT_ALLOWLIST = ["blue","teal","green","yellow","orange","red","pink","purple","slate"];
  const ACCENT_HEX_RE = /^#[0-9a-fA-F]{6}$/;
  function applyDesktopAccent(accent) {
    if (!accent || typeof accent !== "object" || Array.isArray(accent)) return;
    if (accent.version !== 1) return;
    if (!ACCENT_ALLOWLIST.includes(accent.native)) return;
    if (typeof accent.color !== "string" || accent.color.length !== 7 || !ACCENT_HEX_RE.test(accent.color)) return;
    if (typeof accent.light !== "string" || accent.light.length !== 7 || !ACCENT_HEX_RE.test(accent.light)) return;
    const color = accent.color.toLowerCase();
    const light = accent.light.toLowerCase();
    const native = accent.native;
    const palette = color + "|" + light + "|" + native;
    if (palette === lastAccentPalette) return;
    lastAccentPalette = palette;
    let style = document.getElementById("strata-desktop-accent");
    if (!style) {
      style = document.createElement("style");
      style.id = "strata-desktop-accent";
      document.head.appendChild(style);
    }
    style.textContent = ":root{--st-accent:" + light + ";--st-accent-hover:color-mix(in srgb," + light + " 90%,white);--st-accent-ink:#1c1c1e;--st-accent-tint:color-mix(in srgb," + color + " 12%,transparent);--st-accent-text:color-mix(in srgb," + color + " 60%,black);--st-focus:" + color + "}[data-theme=\"dark\"]{--st-accent:" + color + ";--st-accent-hover:color-mix(in srgb," + color + " 90%,black);--st-accent-ink:white;--st-accent-tint:color-mix(in srgb," + color + " 12%,transparent);--st-accent-text:color-mix(in srgb," + color + " 65%,white);--st-focus:" + color + "}";
  }
  // releasing: the release POST itself is in flight (local POST flag).
  // releasePending: local intent from POST start until authoritative GET resolves.
  let releasing = false, releasePending = false;
  let errorText = "", requestEpoch = 0, requestPending = null, requestPendingEpoch = -1, healthPending = null;
  let healthIdentity = null, timer = 0, optionsSignature = "", lastAnnouncement = "";
  const currentEntry = () => catalog?.models.find(model => model.id === catalog.current);
  const labelFor = id => catalog?.models.find(model => model.id === id)?.label || id || "モデル";
  const identity = data => JSON.stringify([data?.generation, data?.current, data?.current_name]);
  // Server-side releasing (possibly started in another tab) counts even when
  // local POST flag is already cleared.
  const releasingNow = () => releasing || (!posting && catalog?.state === "releasing");
  // Everything a release locks: POST in flight, local intent pending, or
  // server-side releasing snapshot.
  const releaseActive = () => releasingNow() || releasePending;
  const ready = () => online && !!catalog && catalog.state === "ready" &&
    !posting && !releaseActive() && healthIdentity === identity(catalog);
  const switching = () => posting || catalog?.state === "switching";

  function syncControls() {
    const send = byId("send-btn");
    if (send) send.disabled = localBusy || !ready() || window.strataHistory?.ready === false;
  }
  function close(restoreFocus = false) {
    menu.hidden = true;
    button.setAttribute("aria-expanded", "false");
    if (restoreFocus && !button.disabled) button.focus();
  }
  function showError(message) {
    errorText = message || "";
    banner.textContent = errorText;
    banner.hidden = !errorText;
  }
  function controls() {
    const changing = switching();
    const releasingUi = releaseActive();
    toolbar.dataset.switching = String(changing);
    toolbar.dataset.releasing = String(releasingUi);
    toolbar.setAttribute("aria-busy", String(changing || releasingUi));
    byId("models-current").textContent = changing ? `${labelFor(pendingTarget || catalog?.target)} に切り替え中…` : currentEntry()?.label || "確認中…";
    button.setAttribute("aria-label", changing ? "モデルを切り替えています" : `使用中のモデル: ${currentEntry()?.label || "確認中"}。モデルを選択`);
    button.disabled = posting || releasingUi;
    const blocked = !online || changing || releasingUi || visibilityPosting || localBusy || !!catalog?.busy;
    for (const option of byId("models-options").querySelectorAll("[data-model]")) {
      const model = catalog.models.find(item => item.id === option.dataset.model);
      option.disabled = blocked || !model.installed || (model.id === catalog.current && catalog.state !== "error");
      option.setAttribute("aria-checked", String(model.id === catalog.current));
      option.dataset.selected = String(model.id === catalog.current);
      option.querySelector(".models-option-state").textContent = !model.installed ? "未準備" :
        model.id === catalog.current ? (catalog.state === "error" ? "再読み込み" : "使用中") : "準備済み";
    }
    let status = "すべてのチャットで共通";
    if (releasingUi) status = "メモリを解放しています… 解放中は送信できません";
    else if (!online) status = catalog ? "サーバーとの接続を確認中" : "モデルを確認しています";
    else if (changing) status = catalog?.phase === "rollback" ? "元のモデルに戻しています…" : "読み込みが終わると送信できます";
    else if (catalog?.state === "error") status = "モデルを読み込めませんでした";
    else if (healthIdentity !== identity(catalog)) status = "モデルの準備を確認しています…";
    else if (localBusy || catalog?.busy) status = "応答が終わると切り替えできます";
    else if (!catalog?.loaded) status = "送信するとモデルを読み込みます";
    byId("models-status").textContent = status;
    byId("models-refresh").disabled = posting;
    byId("models-visibility").disabled = !catalog || !online;
    for (const checkbox of byId("models-visibility-options").querySelectorAll("[data-visibility-model]")) {
      checkbox.disabled = !online || visibilityPosting;
    }
    visibilityDialog.setAttribute("aria-busy", String(visibilityPosting));
    const releaseBtn = byId("memory-release");
    releaseBtn.disabled = !online || !catalog || changing || releasingUi || visibilityPosting || localBusy ||
      !!catalog?.busy || (catalog.state === "ready" && catalog.loaded === false);
    releaseBtn.textContent = releasingUi ? "解放中…" : "RAM・VRAMを解放";
    syncControls();
  }
  function renderOptions() {
    const signature = JSON.stringify(catalog.models);
    if (signature === optionsSignature) return;
    optionsSignature = signature;
    const focused = document.activeElement?.dataset.model;
    const options = byId("models-options"); options.replaceChildren();
    for (const model of catalog.models.filter(model => model.visible !== false)) {
      const option = document.createElement("button");
      option.type = "button"; option.className = "models-option";
      option.dataset.model = model.id;
      option.setAttribute("role", "menuitemradio");
      option.innerHTML = `<span class="models-option-copy"><span class="models-option-heading"><strong></strong><span class="models-option-state"></span></span><span class="models-option-description"></span></span><svg class="models-check" width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" aria-hidden="true"><path d="m5 12 4 4 10-10"/></svg>`;
      option.querySelector("strong").textContent = model.label;
      option.querySelector(".models-option-description").textContent = model.installed ? (model.description || descriptions[model.id] || "この PC に保存されたモデル") : (model.reason || "ダウンロードと準備が必要です");
      option.onclick = () => choose(model.id);
      options.appendChild(option);
    }
    if (!options.children.length) {
      const empty = document.createElement("p");
      empty.className = "models-menu-note";
      empty.textContent = "表示するモデルがありません。「モデルの表示設定」から再表示できます。";
      options.appendChild(empty);
    }
    renderVisibility();
    controls();
    if (focused && !menu.hidden) options.querySelector(`[data-model="${CSS.escape(focused)}"]`)?.focus();
  }
  function renderVisibility() {
    if (!catalog) return;
    const signature = JSON.stringify(catalog.models.map(model => [model.id, model.label, model.visible, model.installed]));
    if (signature === visibilitySignature) return;
    visibilitySignature = signature;
    const focused = document.activeElement?.dataset.visibilityModel;
    const options = byId("models-visibility-options");
    options.replaceChildren();
    for (const model of catalog.models) {
      const row = document.createElement("label"); row.className = "models-visibility-row";
      const checkbox = document.createElement("input"); checkbox.type = "checkbox";
      checkbox.dataset.visibilityModel = model.id;
      checkbox.checked = model.visible !== false;
      checkbox.onchange = () => setVisibility(model.id, checkbox.checked);
      const label = document.createElement("span"); label.textContent = model.label;
      const status = document.createElement("small"); status.textContent = model.installed ? "準備済み" : "未準備";
      row.append(checkbox, label, status); options.appendChild(row);
    }
    if (focused && !visibilityDialog.hidden) options.querySelector(`[data-visibility-model="${CSS.escape(focused)}"]`)?.focus();
  }
  function closeVisibility() {
    visibilityDialog.hidden = true;
    button.focus();
  }
  byId("models-visibility").onclick = () => {
    close(); renderVisibility(); controls(); visibilityDialog.hidden = false;
    (byId("models-visibility-options").querySelector("input") || byId("models-visibility-close")).focus();
  };
  byId("models-visibility-close").onclick = closeVisibility;
  visibilityDialog.addEventListener("click", event => { if (event.target === visibilityDialog) closeVisibility(); });
  visibilityDialog.addEventListener("keydown", event => {
    if (event.key === "Escape") { event.preventDefault(); closeVisibility(); }
    if (event.key === "Tab") {
      const items = [...byId("models-visibility-options").querySelectorAll("input"), byId("models-visibility-close")].filter(item => !item.disabled);
      const index = items.indexOf(document.activeElement);
      if (event.shiftKey && index <= 0) { event.preventDefault(); items[items.length - 1].focus(); }
      else if (!event.shiftKey && (index < 0 || index === items.length - 1)) { event.preventDefault(); items[0].focus(); }
    }
  });
  async function setVisibility(model, visible) {
    if (visibilityPosting || !online) return;
    const restoreCheckbox = document.activeElement?.dataset.visibilityModel === model;
    if (restoreCheckbox) byId("models-visibility-close").focus();
    visibilityPosting = true;
    const epoch = ++requestEpoch;
    const errorNode = byId("models-visibility-error"); errorNode.hidden = true;
    controls();
    try {
      await accept(await request("strata/models/visibility", {method: "POST", body: JSON.stringify({model, visible})}), epoch);
    } catch (error) {
      errorNode.textContent = error.name === "AbortError" ? "表示設定の保存を確認できませんでした。状態を再確認してください。" : error.message;
      errorNode.hidden = false;
    } finally {
      visibilityPosting = false;
      ++requestEpoch;
      visibilitySignature = ""; renderVisibility(); controls();
      if (restoreCheckbox && !visibilityDialog.hidden && document.activeElement === byId("models-visibility-close")) {
        byId("models-visibility-options").querySelector(`[data-visibility-model="${CSS.escape(model)}"]`)?.focus();
      }
      refresh().catch(() => {});
    }
  }
  async function request(url, options = {}) {
    const abort = new AbortController(), timeout = setTimeout(() => abort.abort(), 15000);
    try {
      const response = await fetch(url, {headers: headers(true), cache: "no-store", ...options, signal: abort.signal});
      let data;
      try { data = await response.json(); } catch (_) { throw new Error("サーバーの応答を確認できませんでした。状態を再確認してください。"); }
      if (!response.ok) throw new Error(data.error?.message || `モデルを確認できませんでした（${response.status}）。`);
      return data;
    } finally { clearTimeout(timeout); }
  }
  function validate(data) {
    if (!data || !Array.isArray(data.models) || !["ready", "switching", "releasing", "error"].includes(data.state) ||
        !Number.isSafeInteger(data.generation) || !data.models.every(model =>
          typeof model.id === "string" && typeof model.label === "string" && typeof model.installed === "boolean")) {
      throw new Error("モデルの一覧を確認できませんでした。状態を再確認してください。");
    }
    return data;
  }
  async function updateHealth(snapshot, epoch, force = false) {
    if (snapshot.state !== "ready" || (!force && healthIdentity === identity(snapshot))) return;
    if (healthPending) { await healthPending; if (healthIdentity === identity(snapshot) || epoch !== requestEpoch) return; }
    healthPending = (async () => {
      const data = await request("health");
      if (epoch !== requestEpoch || identity(catalog) !== identity(snapshot) || catalog?.state !== "ready") return;
      if (typeof data.model !== "string" || !Number.isFinite(data.max_context) || data.max_context <= 0) {
        throw new Error("モデルの読み込み情報を確認できませんでした。状態を再確認してください。");
      }
      const expected = snapshot.current_name || snapshot.models.find(model => model.id === snapshot.current)?.model_name;
      if (expected && data.model !== expected) throw new Error("モデルの切り替えを確認しています。しばらくお待ちください。");
      health = data;
      byId("attach-btn").title = data.images ? "Attach a text file or a picture (or drop it here)" : "Attach a text file (or drop it here)";
      byId("chat-empty-sub").textContent = `${data.model} runs on this PC. Nothing leaves it.`;
      healthIdentity = identity(snapshot);
    })();
    try { await healthPending; } finally { healthPending = null; }
  }
  // accept(data, epoch, fromGet): fromGet=true for authoritative GET snapshots,
  // fromGet=false for POST acknowledgements. Only fromGet may resolve releasePending.
  async function accept(data, epoch, fromGet = false) {
    if (epoch !== requestEpoch) return;
    const previous = catalog;
    catalog = validate(data);
    applyDesktopAccent(catalog.desktop_accent);
    online = true;
    showError(typeof catalog.error === "string" ? catalog.error : "");
    renderOptions();
    controls();
    await updateHealth(catalog, epoch);
    if (epoch !== requestEpoch) return;

    // Release outcome resolution: ONLY for GET, matching epoch, local POST
    // finished (releasing=false), and releasePending=true.
    let releaseToast = false;
    if (fromGet && !releasing && releasePending) {
      if (catalog.state === "releasing" || catalog.state === "switching") {
        // Server still releasing/switching: keep intent, controls stay locked.
      } else if (catalog.state === "ready" && catalog.loaded === false && !catalog.error) {
        // Confirmed release success.
        releasePending = false;
        releaseToast = true;
      } else if (catalog.state === "ready" && catalog.loaded === true) {
        // Release was rejected or never started; clear intent, permit retry.
        releasePending = false;
      } else if (catalog.state === "error") {
        // Cleanup failed partway; clear intent, permit retry for leftover resources.
        releasePending = false;
      }
      // Unknown/malformed states: never announce success; keep pending for poll.
    }

    // Set flags BEFORE final controls() so this same GET immediately updates
    // disabled states without needing a second refresh.
    controls();

    // Emit release toast exactly once, after controls are correct.
    if (releaseToast) {
      toast("success", "RAM・VRAMを解放しました", `${labelFor(catalog.current)} は次の送信時に自動的に読み込まれます。会話は保持されています。`, 5000);
    }

    // Model-switch toast: only for actual switches, never for release.
    const announcement = `${catalog.generation}:${catalog.current}`;
    if (previous && ready() && !catalog.error && announcement !== lastAnnouncement &&
        !releasing && !releasePending &&
        (previous.current !== catalog.current || previous.state === "switching")) {
      toast("success", "モデルを切り替えました", `${labelFor(catalog.current)} でこのまま作業できます。`, 4000);
    }
    if (ready()) lastAnnouncement = announcement;

    // Poll while release is active or pending.
    if (releasePending || releaseActive()) schedule();
  }
  function schedule() {
    clearTimeout(timer);
    timer = setTimeout(() => refresh().catch(() => {}), switching() || releaseActive() ? 1000 : document.hidden ? 15000 : 5000);
  }
  async function refresh() {
    if (visibilityPosting) { schedule(); return ready(); }
    if (requestPending) {
      // Reuse only if the pending GET belongs to the current epoch.
      if (requestPendingEpoch === requestEpoch) return requestPending;
      // Obsolete pending: wait for it to settle, then start a fresh GET.
      try { await requestPending; } catch (_) {}
      // Another caller may have already started a current-epoch request.
      if (requestPending && requestPendingEpoch === requestEpoch) return requestPending;
    }
    const epoch = requestEpoch;
    requestPendingEpoch = epoch;
    const promise = (async () => {
      try {
        await accept(await request("strata/models"), epoch, true);
        return ready();
      } catch (error) {
        if (epoch === requestEpoch) {
          online = false;
          showError(error.name === "AbortError" ? "モデルの確認がタイムアウトしました。接続を確認して、再試行してください。" : error.message);
          controls();
        }
        return false;
      } finally {
        // Only clear if no newer request has taken over.
        if (requestPendingEpoch === epoch) {
          requestPending = null;
          requestPendingEpoch = -1;
        }
        schedule();
      }
    })();
    requestPending = promise;
    return promise;
  }
  async function choose(id) {
    if (posting || switching() || releaseActive() || visibilityPosting || localBusy || catalog?.busy || !online) return;
    const selected = catalog?.models.find(model => model.id === id);
    if (!selected?.installed || (id === catalog.current && catalog.state !== "error")) return;
    close(true); posting = true; pendingTarget = id; showError("");
    const epoch = ++requestEpoch;
    controls();
    try {
      const data = await request("strata/models", {method: "POST", body: JSON.stringify({model: id})});
      posting = false; pendingTarget = null;
      await accept(data, epoch, false);
    } catch (error) {
      posting = false; pendingTarget = null;
      online = false;
      showError(error.name === "AbortError" ? "応答を待っています。モデルの状態を再確認します。" : error.message);
    } finally {
      posting = false; pendingTarget = null; controls(); schedule();
    }
  }
  async function releaseMemory() {
    if (releasePending || releasingNow() || posting || switching() || visibilityPosting || localBusy ||
        !online || !catalog || catalog.busy) return;
    // A ready+loaded=false catalog means memory is already released.
    if (catalog.state === "ready" && catalog.loaded === false) return;

    // Lock immediately before any await.
    close();
    const epoch = ++requestEpoch; // Invalidate all earlier GETs/health.
    releasePending = true;
    releasing = true;
    showError("");
    controls();

    try {
      // 202 acknowledges the request; confirmation comes from a fresh GET.
      const data = await request("strata/memory/release", {method: "POST", body: "{}"});
      // Accept POST snapshot: updates catalog/status but NEVER resolves
      // releasePending or shows release success.
      await accept(data, epoch, false);
    } catch (error) {
      // POST may still have started the release server-side. Keep intent.
      showError(error.name === "AbortError" ?
        "解放の応答を確認できません。メモリ状態を再確認しています。" : error.message);
    } finally {
      // Clear ONLY the local POST-in-flight flag. Keep releasePending.
      releasing = false;
      // Invalidate epoch once more so any GET issued during the POST window
      // cannot resolve intent with stale state.
      ++requestEpoch;
      controls();
      // Reconcile with a FRESH GET.
      refresh().catch(() => {});
      schedule();
    }
  }
  function focusOption(last = false) {
    const enabled = [...menu.querySelectorAll("[role^='menuitem']")].filter(item => !item.disabled);
    (last ? enabled.at(-1) : enabled[0])?.focus();
  }
  function open(last = false) {
    if (posting || releaseActive()) return;
    menu.hidden = false; button.setAttribute("aria-expanded", "true");
    focusOption(last);
    refresh().catch(() => {});
  }
  button.onclick = () => menu.hidden ? open() : close(true);
  button.onkeydown = event => {
    if (event.key === "ArrowDown" || event.key === "ArrowUp") { event.preventDefault(); open(event.key === "ArrowUp"); }
  };
  menu.onkeydown = event => {
    if (event.key === "Escape") { event.preventDefault(); event.stopPropagation(); close(true); return; }
    if (event.key === "Tab") { close(); return; }
    if (!["ArrowDown", "ArrowUp", "Home", "End"].includes(event.key)) return;
    event.preventDefault();
    const options = [...menu.querySelectorAll("[role^='menuitem']")].filter(item => !item.disabled);
    if (!options.length) return;
    const index = options.indexOf(document.activeElement);
    const next = event.key === "Home" ? 0 : event.key === "End" ? options.length - 1 :
      (index + (event.key === "ArrowDown" ? 1 : -1) + options.length) % options.length;
    options[next].focus();
  };
  document.addEventListener("pointerdown", event => { if (!toolbar.contains(event.target)) close(); });
  byId("models-refresh").onclick = () => refresh().catch(() => {});
  byId("memory-release").onclick = () => { releaseMemory().catch(() => {}); };
  document.addEventListener("visibilitychange", () => { if (!document.hidden) refresh().catch(() => {}); });
  window.addEventListener("online", () => refresh().catch(() => {}));
  window.strataModels = {
    get ready() { return ready(); },
    get current() { return catalog?.current || null; },
    busy(on) { localBusy = !!on; if (localBusy) close(); controls(); },
    syncControls,
    refresh,
    async prepare() {
      // ready() already excludes releasing/local release intent, so a released
      // (ready+loaded=false) model passes through and the next send reloads it.
      if (localBusy || posting || switching() || releaseActive()) {
        if (switching()) toast("info", "モデルを切り替えています", "読み込みが終わってから送信してください。入力した内容は保持されています。", 5000);
        else if (releaseActive()) toast("info", "メモリを解放しています", "解放が終わってから送信してください。", 5000);
        return false;
      }
      close();
      if (!await refresh() || !ready()) {
        toast("warn", "モデルの準備を確認してください", errorText || "読み込みが終わってから送信してください。", 6000);
        return false;
      }
      try {
        await updateHealth(catalog, requestEpoch, true);
        return ready();
      } catch (error) {
        online = false;
        showError(error.name === "AbortError" ? "モデルの確認がタイムアウトしました。もう一度お試しください。" : error.message);
        controls();
        toast("warn", "モデルの準備を確認してください", errorText, 6000);
        return false;
      }
    },
  };
  controls();
  refresh().catch(() => {});
})();
