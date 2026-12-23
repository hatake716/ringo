// Fit the app to the visible viewport and keep composer details one tap away.
"use strict";
(() => {
  const root = document.documentElement;
  const mobile = matchMedia("(max-width: 640px), (max-width: 999px) and (pointer: coarse)");
  const composer = document.getElementById("composer");
  const rows = [document.getElementById("context-compaction"), document.getElementById("system-profile")].filter(Boolean);
  const details = document.createElement("details");
  details.id = "composer-status";
  details.className = "composer-status";
  const summary = document.createElement("summary");
  summary.setAttribute("aria-live", "polite");
  summary.setAttribute("aria-atomic", "true");
  details.appendChild(summary);
  composer.before(details);
  rows.forEach(row => details.appendChild(row));
  let attention = "", mobileOpen = false, wasMobile = mobile.matches;

  function status() {
    const profile = document.getElementById("system-profile")?.dataset.state;
    const context = document.getElementById("context-compaction")?.dataset.state;
    const errors = [profile === "error" && "profile", context === "error" && "context"].filter(Boolean).join(",");
    summary.textContent = errors ? "状態を確認してください" :
      context === "start" || context === "progress" ? "会話を要約しています…" :
      context === "interrupted" ? "会話の要約を中断しました" :
      profile === "loaded" ? "PC情報を反映済み · 自動要約が有効" : "PC情報を確認中 · 自動要約が有効";
    details.dataset.attention = String(!!errors);
    const newError = errors && errors.split(",").some(error => !attention.split(",").includes(error));
    if (newError) { details.open = true; if (mobile.matches) mobileOpen = true; }
    attention = errors;
  }
  const observer = new MutationObserver(status);
  rows.forEach(row => observer.observe(row, {attributes: true, attributeFilter: ["data-state"]}));

  function layout() {
    // Desktop uses the original expanded rows. A phone keeps its disclosure
    // choice, opening automatically when a new error needs attention.
    if (mobile.matches && !wasMobile) details.open = mobileOpen;
    else if (!mobile.matches) { if (wasMobile) mobileOpen = details.open; details.open = true; }
    wasMobile = mobile.matches;
    viewport();
  }
  let frame = 0;
  function viewport() {
    cancelAnimationFrame(frame);
    frame = requestAnimationFrame(() => {
      const visible = window.visualViewport;
      if (!mobile.matches) {
        root.style.removeProperty("--strata-viewport-height");
        delete root.dataset.strataCompact;
        return;
      }
      // Pinch zoom magnifies the page; it must not shrink its CSS layout.
      if (visible && Math.abs(visible.scale - 1) > .05) return;
      const height = visible?.height || window.innerHeight;
      root.style.setProperty("--strata-viewport-height", `${Math.round(height)}px`);
      root.dataset.strataCompact = String(height <= 500);
    });
  }
  mobile.addEventListener("change", layout);
  details.addEventListener("toggle", () => { if (mobile.matches) mobileOpen = details.open; });
  window.addEventListener("resize", viewport);
  window.visualViewport?.addEventListener("resize", viewport);
  status();
  layout();
})();
