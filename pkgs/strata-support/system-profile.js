// The profile remains on the server. Only its load status is exposed here;
// chat requests independently load the current file before invoking the model.
"use strict";
(() => {
  const row = document.createElement("div");
  row.id = "system-profile";
  row.className = "system-profile";
  row.dataset.state = "loading";
  row.innerHTML = `<span id="system-profile-status" role="status" aria-live="polite" aria-atomic="true">システム情報：読み込み中…</span>
    <span id="system-profile-detail" class="system-profile-detail"></span>
    <button type="button" id="system-profile-retry" class="st-btn st-btn--secondary" hidden>再試行</button>`;
  document.getElementById("composer").before(row);
  const status = document.getElementById("system-profile-status");
  const detail = document.getElementById("system-profile-detail");
  const retry = document.getElementById("system-profile-retry");
  let sequence = 0, controller = null, metadata = null;

  async function refresh() {
    const current = ++sequence;
    controller?.abort();
    const requestController = new AbortController();
    controller = requestController;
    const timeout = setTimeout(() => requestController.abort(), 15000);
    row.dataset.state = "loading";
    status.textContent = "システム情報：読み込み中…";
    detail.textContent = "";
    retry.hidden = true;
    row.title = "SYSTEM_PROFILE.txt を確認しています。";
    try {
      const response = await fetch("system-profile", {
        headers: headers(true), signal: requestController.signal, cache: "no-store"
      });
      const data = await response.json();
      if (!response.ok) throw new Error(data.error?.message || `HTTP ${response.status}`);
      if (data.loaded !== true || typeof data.path !== "string" || typeof data.sha256 !== "string") {
        throw new Error("システム情報の応答を確認できませんでした。");
      }
      if (current !== sequence) return false;
      metadata = data;
      row.dataset.state = "loaded";
      status.textContent = "システム情報：読み込み済み";
      detail.textContent = "構成とアクセス範囲を自動で反映";
      row.title = `${data.path}\n送信時にも最新の内容を読み込みます。`;
      return true;
    } catch (error) {
      if (current !== sequence) return false;
      metadata = null;
      row.dataset.state = "error";
      status.textContent = "システム情報：読み込み失敗";
      detail.textContent = error.name === "AbortError"
        ? "接続がタイムアウトしました。再試行してください。"
        : error.message || "SYSTEM_PROFILE.txt を確認して再試行してください。";
      row.title = detail.textContent;
      retry.hidden = false;
      return false;
    } finally {
      clearTimeout(timeout);
      if (current === sequence) controller = null;
    }
  }
  retry.onclick = refresh;
  window.strataSystemProfile = {refresh, get metadata() { return metadata; }};
  // The history lifecycle refreshes this again when the selected chat is ready.
  refresh();
})();
