// Compaction changes only the model's working context. The full conversation
// remains in chat history, with a small status record on each assistant turn.
"use strict";
(() => {
  const row = document.createElement("div");
  row.id = "context-compaction";
  row.className = "context-compaction";
  row.innerHTML = `<span id="context-compaction-status" role="status" aria-live="polite" aria-atomic="true"></span>
    <span id="context-compaction-detail" class="context-compaction-detail"></span>`;
  (document.getElementById("system-profile") || document.getElementById("composer")).before(row);
  const status = document.getElementById("context-compaction-status");
  const detail = document.getElementById("context-compaction-detail");
  const number = new Intl.NumberFormat("ja-JP");
  const tokenFields = ["before_tokens", "after_tokens", "summary_tokens", "context_tokens", "round", "processed_chunks", "total_chunks"];
  let currentMessages = [], pendingMessage = null;

  function cleanEvent(event) {
    if (!event || !["start", "progress", "complete", "error"].includes(event.event)) return null;
    const result = {event: event.event, time: Date.now()};
    for (const key of tokenFields) {
      if (Number.isSafeInteger(event[key]) && event[key] >= 0) result[key] = event[key];
    }
    if (typeof event.reason === "string") result.reason = event.reason.slice(0, 160);
    if (typeof event.message === "string") result.message = event.message.slice(0, 320);
    return result;
  }
  function count() {
    return currentMessages.reduce((total, message) => {
      const value = message.contextCompaction?.count;
      return total + (Number.isSafeInteger(value) && value > 0 ? value : 0);
    }, 0);
  }
  function show(event = null) {
    row.dataset.state = event?.event || "ready";
    if (!event) {
      status.textContent = "コンテキスト：自動要約が有効";
      detail.textContent = "長い会話も必要な情報を引き継いで継続";
      row.title = "上限に近づくと古い会話とツール結果を要約します。元の会話は履歴に残ります。";
    } else if (event.event === "start" || event.event === "progress") {
      status.textContent = "会話を要約しています…";
      detail.textContent = event.total_chunks > 0 && Number.isSafeInteger(event.processed_chunks)
        ? `${number.format(event.processed_chunks)} / ${number.format(event.total_chunks)} 件を整理済み · 完了後に自動で継続`
        : "完了すると作業を自動で続けます";
      row.title = "必要な情報を残してモデルの作業領域を整理しています。Stop で中断できます。";
    } else if (event.event === "complete") {
      status.textContent = "要約して作業を継続";
      const tokens = Number.isSafeInteger(event.before_tokens) && Number.isSafeInteger(event.after_tokens)
        ? `${number.format(event.before_tokens)} → ${number.format(event.after_tokens)} トークン` : "必要な情報を引き継ぎました";
      const total = count();
      detail.textContent = `${tokens}${total > 1 ? ` · この会話で ${number.format(total)} 回` : ""}`;
      row.title = "モデルには要約と直近の会話を渡します。元の会話とツール結果は履歴に残ります。";
    } else {
      status.textContent = event.event === "interrupted" ? "要約を中断しました" : "会話の要約に失敗しました";
      detail.textContent = event.event === "interrupted" ? "次の送信時に再確認します" : event.message || "次の送信時に再試行します";
      row.title = "元の会話は履歴に残っています。";
    }
  }
  function onEvent(message, rawEvent) {
    const event = cleanEvent(rawEvent);
    if (!event || !message || message.role !== "assistant") return;
    const old = message.contextCompaction;
    const record = message.contextCompaction = {
      count: Number.isSafeInteger(old?.count) && old.count >= 0 ? old.count : 0,
      latest: old?.latest || null,
      pending: null
    };
    if (event.event === "start" || event.event === "progress") {
      record.pending = event;
      pendingMessage = message;
    } else {
      record.latest = event;
      if (event.event === "complete") record.count += 1;
      if (pendingMessage === message) pendingMessage = null;
    }
    show(event);
    window.strataHistory?.changed();
  }
  function restore(list) {
    currentMessages = Array.isArray(list) ? list : [];
    pendingMessage = null;
    let latest = null;
    for (const message of currentMessages) {
      const record = message.contextCompaction;
      if (!record || typeof record !== "object") continue;
      if (record.pending) {
        record.latest = {...record.pending, event: "interrupted"};
        record.pending = null;
      }
      if (record.latest) latest = record.latest;
    }
    show(latest);
  }
  function busy(on) {
    if (on || !pendingMessage) return;
    const record = pendingMessage.contextCompaction;
    if (record?.pending) {
      record.latest = {...record.pending, event: "interrupted"};
      record.pending = null;
      show(record.latest);
    }
    pendingMessage = null;
  }
  window.strataContext = {onEvent, restore, busy};
  show();
})();
