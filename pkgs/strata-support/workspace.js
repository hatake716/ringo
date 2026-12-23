// Per-conversation working folders. Paths are validated by the server and are
// persisted with chat history; browsing never changes a conversation's folder.
"use strict";
(() => {
  const RECENT = "strata.workspace.recent", byId = id => document.getElementById(id);
  const touchInput = () => typeof matchMedia === "function" && matchMedia("(hover: none) and (pointer: coarse)").matches;
  const icons = {
    folder: '<path d="M3 7a2 2 0 0 1 2-2h5l2 2h7a2 2 0 0 1 2 2v9a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2Z"/>',
    chevron: '<path d="m9 5 7 7-7 7"/>', down: '<path d="m6 9 6 6 6-6"/>',
    up: '<path d="m6 12 6-6 6 6M12 6v13"/>', close: '<path d="m6 6 12 12M18 6 6 18"/>',
    home: '<path d="m3 10 9-7 9 7v9a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2Z"/><path d="M9 21v-9h6v9"/>',
    clock: '<circle cx="12" cy="12" r="9"/><path d="M12 7v5l3 2"/>',
  };
  const icon = name => `<svg class="workspace-icon" width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">${icons[name]}</svg>`;
  const base = path => path === "/" ? "/" : path.replace(/\/$/, "").split("/").pop();
  const row = document.createElement("div");
  row.className = "workspace-composer";
  row.innerHTML = `<button type="button" id="workspace-button" class="workspace-chip" aria-haspopup="dialog" aria-controls="workspace-dialog" disabled>${icon("folder")}<span id="workspace-name">作業フォルダー</span>${icon("down")}</button><span id="workspace-announcement" class="workspace-sr-only" role="status" aria-live="polite"></span>`;
  byId("composer").prepend(row);
  const dialog = document.createElement("dialog");
  dialog.id = "workspace-dialog";
  dialog.className = "workspace-dialog";
  dialog.setAttribute("aria-labelledby", "workspace-title");
  dialog.setAttribute("aria-describedby", "workspace-description");
  dialog.innerHTML = `<div class="workspace-heading"><span class="workspace-heading-icon">${icon("folder")}</span><div><h2 id="workspace-title">PC の作業フォルダー</h2><p id="workspace-description">Strata が動いているこの PC のフォルダーを選びます。スマートフォンからも、この場所でファイル操作とコマンドを実行します。</p></div><button type="button" id="workspace-close" class="workspace-icon-button" aria-label="閉じる" autofocus>${icon("close")}</button></div>
    <form id="workspace-path-form" class="workspace-path-form"><label for="workspace-path">この PC 上のフォルダーのパス</label><div class="workspace-path-control"><input id="workspace-path" type="text" placeholder="/home/takeshi/Projects または ~/Projects" autocomplete="off" autocapitalize="off" spellcheck="false" enterkeyhint="go"><button type="submit" id="workspace-go" class="workspace-go" aria-label="入力したフォルダーへ移動">${icon("chevron")}</button></div></form>
    <p id="workspace-error" class="workspace-error" role="alert" hidden></p>
    <div class="workspace-shortcuts"><button type="button" id="workspace-home" class="workspace-shortcut">${icon("home")}ホーム</button><button type="button" id="workspace-default" class="workspace-shortcut">${icon("folder")}既定のフォルダー</button></div>
    <section id="workspace-recent-section" class="workspace-recent-section" aria-label="最近使ったフォルダー" hidden><span class="workspace-section-label">最近使ったフォルダー</span><div id="workspace-recent" class="workspace-recent"></div></section>
    <div class="workspace-browser"><div class="workspace-browser-heading"><button type="button" id="workspace-parent" class="workspace-icon-button" aria-label="一つ上のフォルダーへ" disabled>${icon("up")}</button><nav id="workspace-breadcrumbs" class="workspace-breadcrumbs" aria-label="現在のフォルダー"></nav></div><div id="workspace-directories" class="workspace-directories" role="group" aria-label="フォルダー一覧" aria-busy="false"></div><div class="workspace-browser-footer"><label class="workspace-hidden-label"><input id="workspace-hidden" type="checkbox">隠しフォルダーを表示</label><button type="button" id="workspace-more" class="workspace-more" hidden>さらに表示</button></div></div>
    <div class="workspace-selection"><span class="workspace-selection-icon">${icon("folder")}</span><div><span class="workspace-section-label">選択するフォルダー</span><strong id="workspace-selected-name">—</strong><span id="workspace-selected-path"></span></div></div>
    <div class="workspace-actions"><button type="button" id="workspace-cancel" class="workspace-cancel">キャンセル</button><button type="button" id="workspace-use" class="workspace-use" disabled>このフォルダーを使う</button></div>`;
  document.body.appendChild(dialog);

  let selected = null, defaults = null, metadataRequest = null, locked = true;
  let location = null, browsing = false, saving = false, sequence = 0, controller = null;
  let recent = [];
  try { recent = JSON.parse(localStorage.getItem(RECENT) || "[]"); } catch (_) {}
  if (!Array.isArray(recent)) recent = [];
  recent = [...new Set(recent.filter(p => typeof p === "string" && p.startsWith("/") && p.length < 8192))].slice(0, 6);

  function renderChip() {
    const path = selected || defaults?.default_path;
    byId("workspace-name").textContent = path ? base(path) : "作業フォルダーを選択";
    byId("workspace-button").title = path ? `この PC の作業フォルダー: ${path}` : "この PC の作業フォルダーを選択";
    byId("workspace-button").setAttribute("aria-label", path ? `この PC の作業フォルダー: ${path}。変更する` : "この PC の作業フォルダーを選択");
    byId("workspace-button").disabled = locked || saving;
  }
  function showError(message) {
    byId("workspace-error").textContent = message || "";
    byId("workspace-error").hidden = !message;
  }
  function announceError(message) {
    showError(message);
    byId("workspace-announcement").textContent = message;
    if (!dialog.open && typeof toast === "function") toast("warn", "作業フォルダー", message, 9000);
  }
  async function request(url, options = {}) {
    const response = await fetch(url, {headers: headers(true), cache: "no-store", ...options});
    const data = await response.json();
    if (!response.ok) throw new Error(data.error?.message || `フォルダーを確認できませんでした（${response.status}）。`);
    return data;
  }
  async function metadata(refresh = false) {
    if (defaults && !refresh) return defaults;
    if (metadataRequest) return metadataRequest;
    metadataRequest = (async () => {
      const abort = new AbortController(), timeout = setTimeout(() => abort.abort(), 15000);
      try {
        const data = await request("workspace", {signal: abort.signal});
        if ((data.default_path !== null && typeof data.default_path !== "string") || typeof data.home !== "string") throw new Error("作業フォルダーの設定を確認できませんでした。");
        defaults = data;
        controls();
        return defaults;
      } finally { clearTimeout(timeout); metadataRequest = null; }
    })();
    return metadataRequest;
  }
  function renderSelection() {
    const path = byId("workspace-path").value.trim();
    byId("workspace-selected-name").textContent = path ? base(path) : "フォルダーを選択";
    byId("workspace-selected-path").textContent = path;
    byId("workspace-selected-path").title = path;
    byId("workspace-use").disabled = !path || browsing || saving || locked;
  }
  function controls() {
    renderChip();
    for (const control of dialog.querySelectorAll("button, input")) control.disabled = saving;
    byId("workspace-parent").disabled = saving || browsing || !location?.parent;
    byId("workspace-home").disabled = saving || !defaults;
    byId("workspace-default").disabled = saving || !defaults?.default_path || !!defaults.default_error;
    byId("workspace-more").disabled = saving || browsing;
    byId("workspace-go").disabled = saving || browsing || !byId("workspace-path").value.trim();
    renderSelection();
  }
  function renderRecent() {
    const list = byId("workspace-recent");
    list.replaceChildren();
    for (const path of recent) {
      const button = document.createElement("button");
      button.type = "button";
      button.className = "workspace-recent-item";
      button.innerHTML = icon("clock");
      const name = document.createElement("span"); name.textContent = base(path);
      button.appendChild(name);
      button.title = path;
      button.setAttribute("aria-label", path);
      button.onclick = () => browse(path);
      list.appendChild(button);
    }
    byId("workspace-recent-section").hidden = !recent.length;
  }
  function remember(path) {
    recent = [path, ...recent.filter(p => p !== path)].slice(0, 6);
    try { localStorage.setItem(RECENT, JSON.stringify(recent)); } catch (_) {}
  }
  function renderBreadcrumbs(path) {
    const nav = byId("workspace-breadcrumbs"); nav.replaceChildren();
    let current = "";
    for (const name of ["/", ...path.split("/").filter(Boolean)]) {
      current = name === "/" ? "/" : `${current.replace(/\/$/, "")}/${name}`;
      const destination = current, button = document.createElement("button");
      button.type = "button"; button.textContent = name; button.title = destination;
      button.onclick = () => browse(destination);
      if (destination === path) button.setAttribute("aria-current", "location");
      if (nav.childNodes.length > 1) { const separator = document.createElement("span"); separator.textContent = "/"; separator.setAttribute("aria-hidden", "true"); nav.appendChild(separator); }
      nav.appendChild(button);
    }
    requestAnimationFrame(() => { nav.scrollLeft = nav.scrollWidth; });
  }
  function renderDirectories(data, append) {
    const list = byId("workspace-directories");
    if (!append) list.replaceChildren();
    for (const directory of data.directories) {
      if (typeof directory.name !== "string" || typeof directory.path !== "string") continue;
      const button = document.createElement("button");
      button.type = "button"; button.className = "workspace-directory";
      button.innerHTML = icon("folder");
      const label = document.createElement("span"); label.textContent = directory.name;
      button.appendChild(label); button.insertAdjacentHTML("beforeend", icon("chevron"));
      button.title = directory.path;
      button.setAttribute("aria-label", `${directory.name} を開く`);
      button.onclick = () => browse(directory.path);
      list.appendChild(button);
    }
    if (!list.childNodes.length) {
      const empty = document.createElement("p"); empty.className = "workspace-empty";
      empty.textContent = "この中にフォルダーはありません。";
      list.appendChild(empty);
    }
    byId("workspace-more").hidden = !data.has_more;
  }
  async function browse(path, append = false) {
    if (saving || !dialog.open) return false;
    const current = ++sequence;
    controller?.abort();
    const abort = new AbortController(); controller = abort;
    const timeout = setTimeout(() => abort.abort(), 15000);
    browsing = true; showError("");
    byId("workspace-directories").setAttribute("aria-busy", "true");
    if (!append) {
      byId("workspace-path").value = path;
      byId("workspace-directories").replaceChildren();
      const loading = document.createElement("p"); loading.className = "workspace-empty"; loading.textContent = "フォルダーを読み込み中…";
      byId("workspace-directories").appendChild(loading);
    }
    controls();
    try {
      const query = new URLSearchParams({path, hidden: String(byId("workspace-hidden").checked), limit: "100"});
      if (append && Number.isInteger(location?.next_offset)) query.set("offset", String(location.next_offset));
      const data = await request(`workspace?${query}`, {signal: abort.signal});
      if (current !== sequence || !dialog.open) return false;
      if (typeof data.path !== "string" || !Array.isArray(data.directories)) throw new Error("フォルダーの一覧を確認できませんでした。");
      location = data;
      if ((data.default_path === null || typeof data.default_path === "string") && typeof data.home === "string") { defaults = data; renderChip(); }
      byId("workspace-path").value = data.path;
      renderBreadcrumbs(data.path); renderDirectories(data, append);
      if (!append) byId("workspace-directories").scrollTop = 0;
      return true;
    } catch (error) {
      if (current !== sequence || !dialog.open) return false;
      showError(error.name === "AbortError" ? "読み込みがタイムアウトしました。もう一度お試しください。" : error.message);
      if (!append) { location = null; byId("workspace-directories").replaceChildren(); byId("workspace-breadcrumbs").replaceChildren(); byId("workspace-more").hidden = true; }
      return false;
    } finally {
      clearTimeout(timeout);
      if (current === sequence) { browsing = false; controller = null; byId("workspace-directories").setAttribute("aria-busy", "false"); controls(); }
    }
  }
  function close() {
    if (saving) return;
    ++sequence; controller?.abort(); controller = null; browsing = false;
    if (dialog.open) dialog.close();
    byId("workspace-button").setAttribute("aria-expanded", "false");
  }
  async function open() {
    if (locked || saving) return;
    showError(""); location = null; renderRecent();
    byId("workspace-path").value = selected || defaults?.default_path || "";
    byId("workspace-directories").replaceChildren(); byId("workspace-breadcrumbs").replaceChildren();
    byId("workspace-more").hidden = true;
    dialog.showModal(); byId("workspace-button").setAttribute("aria-expanded", "true");
    controls();
    const current = sequence;
    try {
      await metadata();
      if (!dialog.open || sequence !== current) return;
      await browse(selected || (defaults.default_error ? defaults.path || defaults.home : defaults.default_path));
      if (dialog.open && !selected && defaults.default_error) showError(`${defaults.default_error} 別のフォルダーを選択してください。`);
      if (dialog.open && sequence === current + 1 && !touchInput()) { byId("workspace-path").focus(); byId("workspace-path").select(); }
    } catch (error) {
      if (dialog.open && sequence === current) showError(error.name === "AbortError" ? "作業フォルダーの読み込みがタイムアウトしました。" : error.message);
    }
  }
  async function choose() {
    if (saving || locked || browsing) return;
    const path = byId("workspace-path").value.trim(); if (!path) return;
    saving = true; showError(""); controls();
    byId("workspace-use").textContent = "保存しています…";
    const abort = new AbortController(), timeout = setTimeout(() => abort.abort(), 15000);
    try {
      const data = await request("workspace/validate", {method: "POST", body: JSON.stringify({path}), signal: abort.signal});
      if (typeof data.path !== "string" || !data.path.startsWith("/")) throw new Error("フォルダーのパスを確認できませんでした。");
      if (!window.strataHistory?.setWorkspace) throw new Error("チャットの読み込みが終わってから、もう一度お試しください。");
      if (!await window.strataHistory.setWorkspace(data.path)) throw new Error("フォルダーを保存できませんでした。接続を確認して、もう一度お試しください。");
      selected = data.path; remember(selected);
      byId("workspace-announcement").textContent = `作業フォルダーを ${selected} に変更しました。`;
      saving = false; close();
    } catch (error) {
      showError(error.name === "AbortError" ? "フォルダーの確認がタイムアウトしました。もう一度お試しください。" : error.message);
    } finally {
      clearTimeout(timeout); saving = false; byId("workspace-use").textContent = "このフォルダーを使う"; controls();
    }
  }
  byId("workspace-button").onclick = open;
  byId("workspace-close").onclick = byId("workspace-cancel").onclick = close;
  byId("workspace-path-form").onsubmit = event => { event.preventDefault(); browse(byId("workspace-path").value.trim()); };
  byId("workspace-path").oninput = () => {
    // A late directory response must never overwrite a path being typed.
    ++sequence;
    if (browsing) {
      controller?.abort(); controller = null; browsing = false;
      byId("workspace-directories").setAttribute("aria-busy", "false");
      byId("workspace-directories").replaceChildren();
      byId("workspace-breadcrumbs").replaceChildren();
      byId("workspace-more").hidden = true; location = null;
    }
    showError(""); controls();
  };
  byId("workspace-home").onclick = () => defaults && browse(defaults.home);
  byId("workspace-default").onclick = () => defaults && browse(defaults.default_path);
  byId("workspace-parent").onclick = () => location?.parent && browse(location.parent);
  byId("workspace-hidden").onchange = () => browse(location?.path || byId("workspace-path").value.trim());
  byId("workspace-more").onclick = () => location && browse(location.path, true);
  byId("workspace-use").onclick = choose;
  dialog.addEventListener("cancel", event => { event.preventDefault(); event.stopPropagation(); close(); });
  dialog.addEventListener("keydown", event => { if (event.key === "Escape") event.stopPropagation(); });
  dialog.addEventListener("click", event => { if (event.target === dialog) { const rect = dialog.getBoundingClientRect(); if (event.clientX < rect.left || event.clientX > rect.right || event.clientY < rect.top || event.clientY > rect.bottom) close(); } });
  window.strataWorkspace = {
    get path() { return selected || defaults?.default_path || null; },
    restore(path) { selected = typeof path === "string" && path.startsWith("/") ? path : null; if (!saving) close(); renderChip(); },
    busy(on) { locked = !!on; if (locked && !saving) close(); controls(); },
    async prepare() {
      if (saving || dialog.open) return null;
      try {
        if (!selected) {
          await metadata(true);
          if (defaults.default_error) throw new Error(defaults.default_error);
          if (!defaults.default_path) throw new Error("作業フォルダーを選択してください。");
        }
        return selected || defaults.default_path;
      }
      catch (error) { announceError(error.name === "AbortError" ? "作業フォルダーの確認がタイムアウトしました。フォルダーを選択し直してください。" : error.message); return null; }
    }
  };
  metadata().catch(error => { byId("workspace-announcement").textContent = error.name === "AbortError" ? "作業フォルダーの読み込みがタイムアウトしました。" : error.message; });
})();
