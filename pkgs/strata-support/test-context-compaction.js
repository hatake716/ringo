// Run with node --test test-context-compaction.js. These state tests exercise
// streaming summaries, cancellation and restored history without a live model.
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const test = require("node:test");
const vm = require("node:vm");

function fixture() {
  const nodes = new Map();
  const node = id => {
    if (!nodes.has(id)) nodes.set(id, {dataset: {}, textContent: "", before() {}});
    return nodes.get(id);
  };
  let row, saves = 0;
  const context = {
    document: {createElement() { row = {dataset: {}}; return row; }, getElementById: node},
    window: {strataHistory: {changed() { saves++; }}},
    Intl, Date, Number
  };
  vm.runInNewContext(fs.readFileSync(path.join(__dirname, "context-compaction.js"), "utf8"), context);
  return {api: context.window.strataContext, row, node, get saves() { return saves; }};
}

test("streaming summaries keep original text and tools while recording small metadata", () => {
  const f = fixture();
  const message = {role: "assistant", text: "before", tools: [{result: "original tool result"}]};
  f.api.restore([message]);
  f.api.onEvent(message, {event: "start", before_tokens: 62000, summary: "must not enter history"});
  assert.equal(f.row.dataset.state, "start");
  assert.match(f.node("context-compaction-status").textContent, /要約しています/);
  assert.equal(message.contextCompaction.pending.before_tokens, 62000);
  assert.equal(message.contextCompaction.pending.summary, undefined);
  f.api.onEvent(message, {event: "progress", processed_chunks: 2, total_chunks: 3});
  assert.equal(f.row.dataset.state, "progress");
  assert.match(f.node("context-compaction-detail").textContent, /2 \/ 3/);
  f.api.onEvent(message, {event: "complete", before_tokens: 62000, after_tokens: 16000, summary_tokens: 2000});
  assert.equal(f.row.dataset.state, "complete");
  assert.match(f.node("context-compaction-detail").textContent, /62,000 → 16,000/);
  assert.equal(message.contextCompaction.count, 1);
  assert.equal(message.contextCompaction.pending, null);
  assert.equal(message.text, "before");
  assert.equal(message.tools[0].result, "original tool result");
  assert.equal(f.saves, 3);
});

test("Stop and restored unfinished summaries never claim successful compaction", () => {
  const f = fixture(), message = {role: "assistant"};
  f.api.restore([message]);
  f.api.onEvent(message, {event: "start"});
  f.api.busy(false);
  assert.equal(f.row.dataset.state, "interrupted");
  assert.equal(message.contextCompaction.count, 0);
  assert.equal(message.contextCompaction.pending, null);
  assert.match(f.node("context-compaction-status").textContent, /中断/);
  const saved = {role: "assistant", contextCompaction: {count: 1, pending: {event: "progress"}}};
  f.api.restore([saved]);
  assert.equal(f.row.dataset.state, "interrupted");
  assert.equal(saved.contextCompaction.latest.event, "interrupted");
  assert.equal(saved.contextCompaction.count, 1);
});

test("switching and new chats restore only their own compaction state", () => {
  const f = fixture(), first = {role: "assistant"}, second = {role: "assistant"};
  f.api.restore([first, second]);
  f.api.onEvent(first, {event: "complete", before_tokens: 60000, after_tokens: 12000});
  f.api.onEvent(second, {event: "complete", before_tokens: 61000, after_tokens: 14000});
  assert.match(f.node("context-compaction-detail").textContent, /この会話で 2 回/);
  f.api.restore([]);
  assert.equal(f.row.dataset.state, "ready");
  assert.doesNotMatch(f.node("context-compaction-detail").textContent, /トークン|回/);
  f.api.restore(JSON.parse(JSON.stringify([first, second])));
  assert.equal(f.row.dataset.state, "complete");
  assert.match(f.node("context-compaction-detail").textContent, /61,000 → 14,000/);
});

test("failure reasons are text only and metadata is bounded and validated", () => {
  const f = fixture(), message = {role: "assistant"};
  f.api.restore([message]);
  f.api.onEvent(message, {event: "error", message: "<img onerror=bad>" + "x".repeat(1000), before_tokens: -1});
  assert.equal(f.row.dataset.state, "error");
  assert.equal(message.contextCompaction.latest.message.length, 320);
  assert.equal(message.contextCompaction.latest.before_tokens, undefined);
  assert.equal(message.contextCompaction.count, 0);
  assert.match(f.node("context-compaction-detail").textContent, /^<img/);
  f.api.onEvent(message, {event: "unexpected", before_tokens: 10});
  assert.equal(f.row.dataset.state, "error");
  assert.equal(f.saves, 1);
});
