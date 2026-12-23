// Kindle 専用ウィンドウ（Chromium の --app）の中で本を開く。
//
// Web 版 Kindle のライブラリは、日本のマンガライブラリが有効なとき本を
// window.open(url, "_blank", "noopener,noreferrer") で新しいタブに開く。
// --app のウィンドウはタブを持てないため、Chromium はタブ列とアドレスバーの
// 付いた通常のブラウザウィンドウを別に作ってしまう。
//
// read.amazon.co.jp の中のページを新しいウィンドウに開こうとしたときだけ、
// 同じウィンドウでの移動に置き換える。サイト自身も同じタブで開く経路
// （location.assign）を持っており、読書画面の「戻る」は history.back() か
// ライブラリへの移動なので、そのままライブラリへ戻れる。
// ストアなど別のオリジンへのリンクは、これまでどおり Chromium の通常の
// ウィンドウで開く（同じプロファイルなのでサインインは引き継がれる）。
(() => {
  "use strict";

  // 今の閲覧コンテキストを指す target。それ以外（_blank や名前付き）は新しい窓になる。
  const CURRENT_CONTEXT_TARGETS = new Set(["_self", "_top", "_parent"]);

  const nativeOpen = window.open;

  /** 同じウィンドウで開いてよい（同じオリジンの）URL なら絶対 URL を返す。 */
  function sameOriginHref(url, base) {
    if (url === undefined || url === null) return null;
    const text = String(url);
    // 空の URL は「空の窓を開いてから移動する」書き方なので触らない。
    if (text.trim() === "") return null;
    let resolved;
    try {
      resolved = new URL(text, base);
    } catch {
      return null;
    }
    if (resolved.origin !== window.location.origin) return null;
    return resolved.href;
  }

  /** target が新しい窓を作る指定かを返す。空のときは whenEmpty を返す。 */
  function opensNewContext(target, whenEmpty) {
    const name = String(target ?? "").trim();
    if (name === "") return whenEmpty;
    return !CURRENT_CONTEXT_TARGETS.has(name.toLowerCase());
  }

  function open(url, target, features) {
    // window.open の target は省略すると _blank になる。
    if (opensNewContext(target, true)) {
      const href = sameOriginHref(url, window.location.href);
      if (href !== null) {
        window.location.assign(href);
        // noopener 付きの window.open と同じく、窓の参照は返さない。
        return null;
      }
    }
    return Reflect.apply(nativeOpen, window, arguments);
  }

  window.open = open;

  // <a target="_blank"> で同じオリジンのページへ飛ぶリンクは、既定の動作だけを
  // 同じウィンドウでの移動に変える。サイトが preventDefault して自前で処理する
  // 場合は書き換えた target は使われない。修飾キー付きのクリックは触らない。
  window.addEventListener(
    "click",
    (event) => {
      if (event.button !== 0) return;
      if (event.ctrlKey || event.metaKey || event.shiftKey || event.altKey) return;
      const node = event.target;
      const anchor = node && typeof node.closest === "function" ? node.closest("a[href]") : null;
      if (!anchor || anchor.hasAttribute("download")) return;
      // <a> の target を省略したときは <base target>、それも無ければ _self。
      const own = anchor.getAttribute("target");
      const target = own !== null ? own : (document.querySelector("base[target]")?.getAttribute("target") ?? "");
      if (!opensNewContext(target, false)) return;
      if (sameOriginHref(anchor.getAttribute("href"), document.baseURI) === null) return;
      anchor.setAttribute("target", "_self");
    },
    true,
  );
})();
