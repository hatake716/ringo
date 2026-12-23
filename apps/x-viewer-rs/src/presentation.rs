//! X presentation CSS & DOM scripts injected via WebKit UserContentManager
//! and `evaluate_javascript`. Preserves the exact X DOM selectors and fail-closed
//! compose isolation semantics from `apps/x-viewer/presentation.cjs` & `core.cjs`.

pub const PRESENTATION_CSS: &str = r#"
    [data-x-viewer-inline-composer] { display: none !important; }
    html[data-x-viewer-mode="timeline"] [data-testid="SideNav_NewTweet_Button"] { display: none !important; }
    html[data-x-viewer-mode="compose-window"], html[data-x-viewer-mode="compose-window"] body {
      margin: 0 !important; background: #000 !important; overflow: hidden !important;
    }
    /* fail closed: 投稿ダイアログと補助オーバーレイ以外は文書全体を隠します。
       body自体がpathに標識されるため、body直下の子はpathの例外規則だけで扱います。 */
    html[data-x-viewer-mode="compose-window"]:not([data-x-viewer-window-ready]) body { visibility: hidden !important; }
    [data-x-viewer-window-path] {
      box-sizing: border-box !important;
      position: static !important; inset: auto !important; transform: none !important;
      display: block !important; width: 100% !important; min-width: 0 !important; max-width: none !important;
      height: 100% !important; min-height: 0 !important; max-height: none !important;
      margin: 0 !important; padding: 0 !important; border: 0 !important; border-radius: 0 !important;
      overflow: visible !important;
    }
    [data-x-viewer-window-path] > :not([data-x-viewer-window-path]):not([data-x-viewer-window-dialog]):not([role="dialog"]):not([role="alertdialog"]):not([role="menu"]):not([role="listbox"]):not([role="alert"]):not(:has([role="dialog"], [role="alertdialog"], [role="menu"], [role="listbox"], [role="alert"])) {
      display: none !important;
    }
    [data-x-viewer-window-dialog] {
      box-sizing: border-box !important;
      position: static !important; inset: auto !important; transform: none !important;
      width: 100% !important; min-width: 0 !important; max-width: none !important;
      height: 100% !important; min-height: 0 !important; max-height: none !important;
      margin: 0 !important; border: 0 !important; border-radius: 0 !important;
      overflow: hidden auto !important;
    }
    /* 編集中に本文が一時的に消えても補助ダイアログ・メニュー・エラー表示を維持します。 */
    html[data-x-viewer-mode="compose-window"][data-x-viewer-window-editing] [role="dialog"],
    html[data-x-viewer-mode="compose-window"][data-x-viewer-window-editing] [role="alertdialog"],
    html[data-x-viewer-mode="compose-window"][data-x-viewer-window-editing] [role="menu"],
    html[data-x-viewer-mode="compose-window"][data-x-viewer-window-editing] [role="listbox"],
    html[data-x-viewer-mode="compose-window"][data-x-viewer-window-editing] [role="alert"] { visibility: visible !important; }
"#;

const INSTALL_PRESENTATION_FN: &str = r#"(function installPresentation(mode) {
  if (location.protocol !== 'https:' || !['x.com', 'www.x.com', 'twitter.com', 'www.twitter.com'].includes(location.hostname)) return 'page';
  if (window.__xViewerPresentation) return window.__xViewerPresentation();
  document.documentElement.setAttribute('data-x-viewer-mode', mode);
  const editorSelector = '[data-testid^="tweetTextarea_"]';
  const submitSelector = '[data-testid="tweetButton"], [data-testid="tweetButtonInline"]';
  function containsFeed(node) { return !!node.querySelector('[role="region"], [data-testid="tweet"]'); }
  function isReplyOrDetail(editor, candidate) {
    if (editor.closest('[role="dialog"], [aria-modal="true"], #layers, [data-testid="sheetDialog"], article, [data-testid="tweet"]')) return true;
    const firstTweet = document.querySelector('[data-testid="tweet"], article');
    if (firstTweet && (firstTweet.compareDocumentPosition(editor) & Node.DOCUMENT_POSITION_FOLLOWING)) return true;
    const scope = candidate || editor;
    const text = scope.innerText || scope.textContent || '';
    if (/返信先:|Replying to|返信をポスト|Post your reply/.test(text) &&
        (!firstTweet || !(firstTweet.compareDocumentPosition(scope) & Node.DOCUMENT_POSITION_FOLLOWING))) return true;
    return false;
  }
  function refresh() {
    if (mode === 'timeline') {
      document.querySelectorAll('[data-x-viewer-inline-composer]').forEach(node => node.removeAttribute('data-x-viewer-inline-composer'));
      const detail = /\/status\/\d+(?:\/|$)/.test(location.pathname);
      document.documentElement.toggleAttribute('data-x-viewer-detail', detail);
      if (detail) return 'page';
      for (const editor of document.querySelectorAll(editorSelector)) {
        const boundary = editor.closest('[data-testid="primaryColumn"], main') || document.body;
        let root = editor.parentElement;
        let candidate;
        while (root && root !== boundary && !containsFeed(root)) {
          if (root.querySelector(submitSelector)) { candidate = root; break; }
          root = root.parentElement;
        }
        if (!candidate || isReplyOrDetail(editor, candidate)) continue;
        while (candidate.parentElement && candidate.parentElement !== boundary && !containsFeed(candidate.parentElement)) {
          if ([...candidate.parentElement.querySelectorAll('[role="tablist"] [role="tab"]')].some(tab => !candidate.contains(tab)
            && ['おすすめ', 'フォロー中', 'for you', 'following'].includes(tab.textContent.trim().toLowerCase()))) break;
          candidate = candidate.parentElement;
        }
        candidate.setAttribute('data-x-viewer-inline-composer', '');
      }
      return 'page';
    }
    document.querySelectorAll('[data-x-viewer-window-dialog], [data-x-viewer-window-path]').forEach(node => {
      node.removeAttribute('data-x-viewer-window-dialog');
      node.removeAttribute('data-x-viewer-window-path');
    });
    const root = document.documentElement;
    root.removeAttribute('data-x-viewer-window-ready');
    if (location.pathname === '/' || /login|flow|onboarding/.test(location.pathname)) return 'login';
    const editors = [...document.querySelectorAll(editorSelector)];
    const editor = editors.find(node => node.closest('[role="dialog"]'))
      || (/^\/compose\/(?:post|tweet)\/?$/.test(location.pathname) ? editors[0] : null);
    const onComposeRoute = /^\/compose\/(?:post|tweet)\/?$/.test(location.pathname);
    const dialog = editor?.closest('[role="dialog"]')
      || (onComposeRoute ? editor?.closest('[data-testid="sheetDialog"], [data-testid="primaryColumn"], main') : null);
    if (!dialog) {
      const aux = [...document.querySelectorAll('[role="dialog"], [role="alertdialog"], [role="menu"], [role="listbox"], [role="alert"]')]
        .filter(node => node !== document.body && node.checkVisibility());
      if (onComposeRoute && root.hasAttribute('data-x-viewer-window-editing')) return 'editing';
      if (aux.length) return 'editing';
      root.removeAttribute('data-x-viewer-window-editing');
      return onComposeRoute ? 'waiting' : 'closed';
    }
    dialog.setAttribute('data-x-viewer-window-dialog', '');
    for (let parent = dialog.parentElement; parent; parent = parent.parentElement) parent.setAttribute('data-x-viewer-window-path', '');
    root.setAttribute('data-x-viewer-window-ready', '');
    root.setAttribute('data-x-viewer-window-editing', '');
    return 'ready';
  }
  let pending = false;
  const observer = new MutationObserver(() => {
    if (pending) return;
    pending = true;
    queueMicrotask(() => { pending = false; refresh(); });
  });
  if (document.body) {
    observer.observe(document.body, { childList: true, subtree: true, attributes: true, attributeFilter: ['data-testid', 'role', 'contenteditable'] });
  }
  window.__xViewerPresentation = refresh;
  return refresh();
})"#;

const SELECT_HOME_TAB_FN: &str = r#"(function selectHomeTab(kind) {
  if (location.protocol !== 'https:' || !['x.com', 'www.x.com', 'twitter.com', 'www.twitter.com'].includes(location.hostname)
      || !/^\/home\/?$/.test(location.pathname)) return 'page';
  const labels = kind === 0 ? ['おすすめ', 'for you'] : ['フォロー中', 'following'];
  const tabs = [...document.querySelectorAll('[role="tablist"] [role="tab"]')];
  const target = tabs.find(tab => labels.includes(tab.textContent.trim().toLowerCase()));
  if (!target) return 'waiting';
  if (target.getAttribute('aria-selected') === 'true') return 'selected';
  target.click();
  return 'clicked';
})"#;

pub fn install_presentation_script(mode: &str) -> String {
    let quoted = serde_json::to_string(mode).unwrap_or_else(|_| "\"timeline\"".to_string());
    format!("{INSTALL_PRESENTATION_FN}({quoted})")
}

pub fn select_home_tab_script(kind: usize) -> String {
    format!("{SELECT_HOME_TAB_FN}({kind})")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presentation_scripts_and_css_preserve_selectors() {
        assert!(PRESENTATION_CSS.contains("[data-x-viewer-inline-composer]"));
        assert!(PRESENTATION_CSS.contains("[data-x-viewer-window-ready]"));
        assert!(PRESENTATION_CSS.contains("SideNav_NewTweet_Button"));

        let timeline = install_presentation_script("timeline");
        assert!(timeline.ends_with("(\"timeline\")"));
        assert!(timeline.contains("tweetTextarea_"));
        assert!(timeline.contains("Replying to"));

        let compose = install_presentation_script("compose-window");
        assert!(compose.ends_with("(\"compose-window\")"));
        assert!(compose.contains("data-x-viewer-window-editing"));

        assert!(select_home_tab_script(0).ends_with("(0)"));
        assert!(select_home_tab_script(1).ends_with("(1)"));
    }
}
