// An explicit, portable bridge from browser preferences to the native app.
// Credentials are excluded. Restored chats get new IDs and never replace chats.
"use strict";
(() => {
  const MAX_BYTES = 100 * 1024 * 1024;
  const ROLES = new Set(["system", "developer", "user", "assistant", "tool", "function"]);
  const get = key => { try { return JSON.parse(localStorage.getItem(key)); } catch (_) { return null; } };
  const box = document.createElement("div");
  box.className = "st-card"; box.id = "data-transfer";
  const title = document.createElement("span"); title.className = "card-title"; title.textContent = "履歴と設定の移行";
  const note = document.createElement("p"); note.className = "muted small";
  note.textContent = "履歴と画面設定を JSON ファイルで移行できます。API キーは含めません。復元した履歴は新しい会話として追加されます。ブラウザーの設定をアプリへ移す場合は、元のブラウザーで書き出してください。";
  const actions = document.createElement("div"); actions.style.cssText = "display:flex;gap:8px;flex-wrap:wrap";
  const exportButton = document.createElement("button"), importButton = document.createElement("button");
  for (const button of [exportButton, importButton]) { button.type = "button"; button.className = "st-btn st-btn--secondary"; }
  exportButton.textContent = "履歴と設定を書き出す"; importButton.textContent = "ファイルから復元";
  const file = document.createElement("input"); file.type = "file"; file.accept = ".json,application/json"; file.hidden = true;
  const status = document.createElement("p"); status.className = "muted small"; status.setAttribute("role", "status"); status.setAttribute("aria-live", "polite");
  actions.append(exportButton, importButton); box.append(title, note, actions, file, status);
  document.querySelector("#view-about .about").appendChild(box);
  let working = false;
  function controls(on) { working = on; exportButton.disabled = importButton.disabled = on; }
  async function request(path, init = {}) {
    const response = await fetch(path, {...init, headers: headers(true), cache: "no-store"});
    const result = await response.json();
    if (!response.ok) throw new Error(result.error?.message || `HTTP ${response.status}`);
    return result;
  }
  function preferences(value) {
    if (!value || typeof value !== "object" || Array.isArray(value)) throw new Error("画面設定の形式が不正です。");
    const clean = {};
    if (value.theme !== undefined) {
      if (!["light", "dark"].includes(value.theme)) throw new Error("テーマの形式が不正です。");
      clean.theme = value.theme;
    }
    if (value.sampling !== undefined) {
      const s = value.sampling;
      // Preserve valid stored request values, even outside the drawer's slider
      // range. The server clamps top_k=0/wide values and treats seed<=0 and
      // max<=0 as defaults; migration must not reinterpret these preferences.
      const integerSetting = n => n === "" || typeof n === "number" && Number.isSafeInteger(n) ||
        typeof n === "string" && /^[+-]?\d+$/.test(n) && Number.isSafeInteger(+n);
      if (!s || typeof s !== "object" || Array.isArray(s) || !["none", "low", "medium", "high"].includes(s.thinking) ||
          typeof s.temperature !== "number" || !Number.isFinite(s.temperature) ||
          typeof s.top_p !== "number" || !Number.isFinite(s.top_p) ||
          !Number.isSafeInteger(s.top_k) || ![s.max, s.seed].every(integerSetting) ||
          ![s.show, s.esp, s.mcp].every(n => typeof n === "boolean")) throw new Error("生成設定の形式が不正です。");
      clean.sampling = Object.fromEntries(["thinking", "temperature", "top_p", "top_k", "max", "seed", "show", "esp", "mcp"].map(key => [key, s[key]]));
    }
    if (value.recent !== undefined) {
      if (!Array.isArray(value.recent) || value.recent.length > 6 || !value.recent.every(p => typeof p === "string" && p.startsWith("/") && p.length <= 4096 && !p.includes("\0"))) throw new Error("最近使ったフォルダーの形式が不正です。");
      clean.recent = value.recent;
    }
    return clean;
  }
  function validateBackup(data) {
    if (data?.format !== "strata-webui-backup" || data.version !== 1 || !Array.isArray(data.chats) || data.chats.length > 5000) throw new Error("Strata の移行ファイルではありません。");
    const config = preferences(data.settings);
    const chats = data.chats.map(chat => {
      if (!chat || typeof chat.title !== "string" || !chat.title.trim() || chat.title.length > 512 ||
          !Array.isArray(chat.messages) || chat.messages.some(m => !m || typeof m !== "object" || !ROLES.has(m.role)) ||
          (chat.workspace != null && (typeof chat.workspace !== "string" || !chat.workspace.startsWith("/") || chat.workspace.length > 4096 || chat.workspace.includes("\0")))) throw new Error("会話データの形式が不正です。");
      const result = {title: chat.title, messages: chat.messages, workspace: chat.workspace ?? null, revision: 0};
      if (Number.isSafeInteger(chat.created_at) && chat.created_at >= 0 && chat.created_at <= Date.now()) result.created_at = chat.created_at;
      if (new TextEncoder().encode(JSON.stringify(result)).length > 20 * 1024 * 1024) throw new Error(`「${chat.title}」は 1 会話の保存上限 20 MiB を超えています。`);
      return result;
    });
    return {settings: config, chats};
  }
  function currentPreferences() {
    const result = {sampling: {...DEFAULTS, ...settings}, recent: get("strata.workspace.recent") || []};
    const theme = localStorage.getItem("strata.theme");
    if (theme) result.theme = theme;
    return preferences(result);
  }
  async function ready() {
    await window.strataHistory?.readyPromise;
    if (busy || !window.strataHistory?.ready) throw new Error("応答が終わってから、もう一度お試しください。");
    if (!await window.strataHistory.flush()) throw new Error("現在の会話を保存できませんでした。接続を確認して再試行してください。");
  }
  exportButton.onclick = async () => {
    if (working) return;
    controls(true); status.textContent = "会話を保存して書き出しています…";
    try {
      await ready();
      const index = await request("chat-history"), chats = [];
      for (const item of index.chats) {
        status.textContent = `会話を読み込んでいます… ${chats.length + 1} / ${index.chats.length}`;
        const chat = await request(`chat-history/${item.id}`);
        chats.push({title: chat.title, messages: chat.messages, workspace: chat.workspace ?? null, created_at: chat.created_at});
      }
      const blob = new Blob([JSON.stringify({format: "strata-webui-backup", version: 1, exported_at: new Date().toISOString(), settings: currentPreferences(), chats}, null, 2)], {type: "application/json"});
      if (blob.size > MAX_BYTES) throw new Error("移行ファイルが 100 MiB を超えています。会話ごとに Markdown で書き出してください。");
      await window.strataSaveFile(blob, `strata-backup-${new Date().toISOString().replace(/[:.]/g, "-")}.json`);
      status.textContent = `${chats.length} 件の会話と画面設定を書き出しました。API キーは含めていません。`;
    } catch (error) { status.textContent = error.message; toast("error", "書き出せませんでした", error.message, 8000); }
    finally { controls(false); }
  };
  function confirmRestore(count) {
    return new Promise(resolve => {
      const dialog = document.createElement("dialog"); dialog.className = "mobile-copy-dialog";
      const heading = document.createElement("h2"); heading.textContent = "履歴と設定を復元しますか？";
      const text = document.createElement("p"); text.textContent = `${count} 件の会話を追加し、ファイル内の画面設定を反映します。現在の会話は保持されます。API キーは変更しません。`;
      const actions = document.createElement("div"); actions.style.cssText = "display:flex;gap:8px";
      const cancel = document.createElement("button"), ok = document.createElement("button");
      cancel.type = ok.type = "button"; cancel.className = "st-btn st-btn--secondary"; ok.className = "st-btn st-btn--primary";
      cancel.textContent = "キャンセル"; ok.textContent = "復元する";
      cancel.onclick = () => dialog.close("cancel"); ok.onclick = () => dialog.close("restore");
      actions.append(cancel, ok); dialog.append(heading, text, actions); document.body.appendChild(dialog);
      dialog.onclose = () => { const accepted = dialog.returnValue === "restore"; dialog.remove(); resolve(accepted); };
      dialog.showModal(); cancel.focus();
    });
  }
  importButton.onclick = () => { file.value = ""; file.click(); };
  file.onchange = async () => {
    const selected = file.files[0]; if (!selected || working) return;
    let imported = 0;
    controls(true); status.textContent = "移行ファイルを確認しています…";
    try {
      if (selected.size > MAX_BYTES) throw new Error("移行ファイルは 100 MiB 以内にしてください。");
      const data = validateBackup(JSON.parse(await selected.text()));
      if (!await confirmRestore(data.chats.length)) { status.textContent = "復元をキャンセルしました。"; return; }
      await ready();
      for (const chat of data.chats) {
        status.textContent = `会話を追加しています… ${imported + 1} / ${data.chats.length}`;
        const bytes = crypto.getRandomValues(new Uint8Array(16)); bytes[6] = bytes[6] & 15 | 64; bytes[8] = bytes[8] & 63 | 128;
        const h = [...bytes].map(b => b.toString(16).padStart(2, "0")).join("");
        const id = `${h.slice(0, 8)}-${h.slice(8, 12)}-${h.slice(12, 16)}-${h.slice(16, 20)}-${h.slice(20)}`;
        await request(`chat-history/${id}`, {method: "PUT", body: JSON.stringify(chat)}); imported++;
      }
      const p = data.settings;
      if (p.theme) { localStorage.setItem("strata.theme", p.theme); setTheme(p.theme, false); }
      if (p.sampling) { store.set("sampling", p.sampling); settings = {...DEFAULTS, ...p.sampling}; }
      if (p.recent) localStorage.setItem("strata.workspace.recent", JSON.stringify(p.recent));
      await window.strataHistory.retry();
      status.textContent = `${imported} 件の会話と画面設定を復元しました。最近使ったフォルダーは、画面の再読み込み後に反映されます。`;
      toast("success", "復元しました", `${imported} 件の会話を追加しました。`, 7000);
    } catch (error) { status.textContent = `${imported ? `${imported} 件は追加済みです。` : ""}${error.message}`; toast("error", "復元を完了できませんでした", status.textContent, 10000); }
    finally { controls(false); }
  };
})();
