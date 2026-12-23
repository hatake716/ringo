// extension/same-window.js の単体テスト（node --test）。
// 実ブラウザでの確認は Xvfb + 同じ Chromium で別に行う。ここでは判定の境界を固める。
"use strict";

const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

const SOURCE = fs.readFileSync(path.join(__dirname, "..", "extension", "same-window.js"), "utf8");
const LIBRARY = "https://read.amazon.co.jp/kindle-library?tabView=all";

function fakeAnchor(attrs) {
  const map = new Map(Object.entries(attrs));
  return {
    getAttribute: (name) => (map.has(name) ? map.get(name) : null),
    setAttribute: (name, value) => map.set(name, String(value)),
    hasAttribute: (name) => map.has(name),
    closest(selector) {
      assert.equal(selector, "a[href]");
      return map.has("href") ? this : null;
    },
  };
}

function load({ href = LIBRARY, baseTarget = null } = {}) {
  const assigned = [];
  const nativeCalls = [];
  const listeners = [];
  const url = new URL(href);
  const window = {
    location: {
      href: url.href,
      origin: url.origin,
      assign: (to) => assigned.push(to),
    },
    addEventListener: (type, listener, capture) => listeners.push({ type, listener, capture }),
  };
  window.open = function (...args) {
    nativeCalls.push({ self: this, args });
    return "native-window";
  };
  const document = {
    baseURI: url.href,
    querySelector(selector) {
      assert.equal(selector, "base[target]");
      return baseTarget === null ? null : fakeAnchor({ target: baseTarget });
    },
  };
  vm.runInNewContext(SOURCE, { window, document, URL });
  const click = (target, init = {}) => {
    const event = { button: 0, ctrlKey: false, metaKey: false, shiftKey: false, altKey: false, target, ...init };
    for (const { type, listener } of listeners) if (type === "click") listener(event);
  };
  return { window, assigned, nativeCalls, listeners, click };
}

test("ライブラリが本を開く呼び方は同じウィンドウでの移動になる", () => {
  const app = load();
  const result = app.window.open(
    "https://read.amazon.co.jp/kindle-library/manga-wr/B000TEST01?ref_=kwl_kr_iv_rec_1",
    "_blank",
    "noopener,noreferrer",
  );
  assert.equal(result, null);
  assert.deepEqual(app.assigned, ["https://read.amazon.co.jp/kindle-library/manga-wr/B000TEST01?ref_=kwl_kr_iv_rec_1"]);
  assert.equal(app.nativeCalls.length, 0);
});

test("相対 URL・target 省略・名前付き target も同じオリジンなら同じウィンドウ", () => {
  const app = load();
  app.window.open("/manga/B000TEST01");
  app.window.open("?asin=B000TEST02", "kindle-reader");
  app.window.open(new URL("https://read.amazon.co.jp/notebook"), "");
  assert.deepEqual(app.assigned, [
    "https://read.amazon.co.jp/manga/B000TEST01",
    "https://read.amazon.co.jp/kindle-library?asin=B000TEST02",
    "https://read.amazon.co.jp/notebook",
  ]);
  assert.equal(app.nativeCalls.length, 0);
});

test("別オリジン・空の URL・javascript: ・壊れた URL は本来の window.open に渡す", () => {
  const app = load();
  const cases = [
    ["https://www.amazon.co.jp/dp/B000TEST01", "_blank"],
    ["http://read.amazon.co.jp/kindle-library", "_blank"],
    ["", "_blank"],
    [undefined],
    ["javascript:void(0)", "_blank"],
    ["http://[", "_blank"],
    ["about:blank", "_blank"],
  ];
  for (const args of cases) {
    assert.equal(app.window.open(...args), "native-window");
  }
  assert.equal(app.assigned.length, 0);
  assert.equal(app.nativeCalls.length, cases.length);
  assert.deepEqual(app.nativeCalls[0].args, ["https://www.amazon.co.jp/dp/B000TEST01", "_blank"]);
  // 本来の関数は window を this にして呼ぶ。
  assert.ok(app.nativeCalls.every((call) => call.self === app.window));
});

test("今のウィンドウを指す target はそのまま本来の window.open に渡す", () => {
  const app = load();
  for (const target of ["_self", "_top", "_parent", "_SELF", " _top "]) {
    app.window.open("/manga/B000TEST01", target);
  }
  assert.equal(app.assigned.length, 0);
  assert.equal(app.nativeCalls.length, 5);
});

test("同じオリジンの <a target=_blank> は既定の動作だけ同じウィンドウにする", () => {
  const app = load();
  const anchor = fakeAnchor({ href: "/notebook", target: "_blank" });
  app.click(anchor);
  assert.equal(anchor.getAttribute("target"), "_self");
  assert.equal(app.assigned.length, 0, "移動そのものはブラウザの既定の動作に任せる");
  // 捕捉段階で登録し、サイトのハンドラーより先に動く。
  assert.ok(app.listeners.some((l) => l.type === "click" && l.capture === true));
});

test("<base target=_blank> を継ぐリンクも同じウィンドウにする", () => {
  const app = load({ baseTarget: "_blank" });
  const anchor = fakeAnchor({ href: "https://read.amazon.co.jp/notebook" });
  app.click(anchor);
  assert.equal(anchor.getAttribute("target"), "_self");
});

test("触らないクリック: 修飾キー・中ボタン・別オリジン・target なし・download", () => {
  const app = load();
  const untouched = [
    [fakeAnchor({ href: "/notebook", target: "_blank" }), { ctrlKey: true }],
    [fakeAnchor({ href: "/notebook", target: "_blank" }), { shiftKey: true }],
    [fakeAnchor({ href: "/notebook", target: "_blank" }), { metaKey: true }],
    [fakeAnchor({ href: "/notebook", target: "_blank" }), { button: 1 }],
    [fakeAnchor({ href: "https://www.amazon.co.jp/", target: "_blank" }), {}],
    [fakeAnchor({ href: "/notebook" }), {}],
    [fakeAnchor({ href: "/notebook", target: "" }), {}],
    [fakeAnchor({ href: "/notebook", target: "_blank", download: "" }), {}],
  ];
  for (const [anchor, init] of untouched) {
    const before = anchor.getAttribute("target");
    app.click(anchor, init);
    assert.equal(anchor.getAttribute("target"), before);
  }
  // リンクの外（closest が無い・a[href] でない）を押しても例外にならない。
  app.click(null);
  app.click({});
  app.click(fakeAnchor({ target: "_blank" }));
});
