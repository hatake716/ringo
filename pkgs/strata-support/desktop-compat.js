// The native app reuses this exact page through its same-origin /local/ proxy.
// Ordinary browsers keep their own download manager, picker and clipboard.
"use strict";
(() => {
  const nativeFrame = window.parent !== window && location.pathname.startsWith("/local/");
  function browserSave(blob, name) {
    const anchor = document.createElement("a");
    anchor.href = URL.createObjectURL(blob); anchor.download = name;
    document.body.appendChild(anchor); originalClick.call(anchor); anchor.remove();
    setTimeout(() => URL.revokeObjectURL(anchor.href), 10000);
  }
  const originalClick = HTMLAnchorElement.prototype.click;
  async function saveFile(blob, name) {
    if (!nativeFrame) { browserSave(blob, name); return; }
    if (blob.size > 100 * 1024 * 1024) throw new Error("保存できるファイルは 100 MiB 以内です。");
    const data = await new Promise((resolve, reject) => {
      const reader = new FileReader();
      reader.onload = () => resolve(String(reader.result).split(",", 2)[1]);
      reader.onerror = () => reject(new Error("保存データを読み込めませんでした。"));
      reader.readAsDataURL(blob);
    });
    const response = await fetch("desktop/download", {method: "POST", headers: headers(true), body: JSON.stringify({name, data})});
    const result = await response.json();
    if (!response.ok || !result.saved) throw new Error(result.error?.message || "ファイルを保存できませんでした。");
    toast("success", "ファイルを保存しました", result.path, 9000);
    return result;
  }
  window.strataSaveFile = saveFile;
  const saveAnchor = anchor => fetch(anchor.href).then(response => {
    if (!response.ok) throw new Error("保存データを読み込めませんでした。");
    return response.blob();
  }).then(blob => saveFile(blob, anchor.download || "strata-export.json"))
    .catch(error => toast("error", "保存できませんでした", error.message, 9000));
  if (nativeFrame) {
    window.addEventListener("message", event => {
      if (event.source !== window.parent || event.origin !== location.origin ||
          !["strata:native-drag", "strata:native-drop"].includes(event.data?.type)) return;
      window.dispatchEvent(new CustomEvent(event.data.type, {detail: event.data.detail}));
    });
    // app.js creates its Markdown anchor off-document and calls click(). Handle
    // that path as well as visible links; both go through the same actual save.
    HTMLAnchorElement.prototype.click = function () {
      if (this.download && /^(blob:|data:)/.test(this.href)) { void saveAnchor(this); return; }
      return originalClick.call(this);
    };
    document.addEventListener("click", event => {
      const anchor = event.target.closest?.("a[download]");
      if (!anchor?.download || !/^(blob:|data:)/.test(anchor.href)) return;
      event.preventDefault(); void saveAnchor(anchor);
    });
    window.addEventListener("strata:native-drag", event => {
      document.getElementById("composer").classList.toggle("dragging", event.detail === "enter");
    });
    window.addEventListener("strata:native-drop", async event => {
      document.getElementById("composer").classList.remove("dragging");
      if (document.getElementById("attach-btn").disabled) return;
      const refs = Array.isArray(event.detail) ? event.detail.slice(0, 10) : [];
      const files = [];
      for (const ref of refs) {
        if (typeof ref?.id !== "string" || !/^[0-9a-f-]{36}$/.test(ref.id) || typeof ref.name !== "string" || !ref.name) continue;
        try {
          const response = await fetch(`/api/app/drop/${ref.id}`);
          if (response.ok) {
            let type = typeof ref.type === "string" ? ref.type : "application/octet-stream";
            // The native host's short MIME table labels AVIF/TIFF/SVG as binary.
            // Match the ordinary file picker so existing image acceptance and
            // the WebUI's image-size/model-capability checks still apply.
            if (!type || type === "application/octet-stream") {
              const extension = ref.name.split(".").at(-1).toLowerCase();
              type = ({png: "image/png", apng: "image/apng", jpg: "image/jpeg", jpeg: "image/jpeg", jfif: "image/jpeg",
                gif: "image/gif", webp: "image/webp", bmp: "image/bmp", avif: "image/avif", svg: "image/svg+xml",
                tif: "image/tiff", tiff: "image/tiff", ico: "image/x-icon", heic: "image/heic", heif: "image/heif"})[extension] || type;
            }
            files.push(new File([await response.blob()], ref.name, {type}));
          }
        } catch (_) { /* Show the files that arrived; report a failed drop below. */ }
      }
      if (files.length) addFiles(files);
      else if (refs.length) toast("warn", "ファイルを添付できませんでした", "添付ボタンからファイルを選択してください。", 7000);
    });
    // API clients connect to the existing model service, not the app's UI host.
    const originalAbout = renderAbout;
    renderAbout = function (...args) {
      originalAbout(...args);
      const model = args[0]?.model;
      facts(document.getElementById("facts-api"), [
        ["OpenAI base URL", "http://127.0.0.1:8080/v1", true],
        ["Anthropic base URL", "http://127.0.0.1:8080", true], ["Model name", model, true]
      ]);
    };
  }
  // WebKit has no image context-menu download manager. Offer an explicit save
  // action for generated pictures in both environments using the same helper.
  const results = document.getElementById("img-results");
  const imageButtons = () => {
    for (const figure of results.querySelectorAll("figure:not([data-save-image])")) {
      const image = figure.querySelector("img");
      if (!image) continue;
      figure.dataset.saveImage = "true";
      const button = document.createElement("button");
      button.type = "button"; button.className = "st-btn st-btn--secondary"; button.textContent = "画像を保存";
      button.onclick = async () => {
        button.disabled = true;
        try { await saveFile(await (await fetch(image.src)).blob(), `strata-image-${Date.now()}.png`); }
        catch (error) { toast("error", "画像を保存できませんでした", error.message, 8000); }
        finally { button.disabled = false; }
      };
      figure.appendChild(button);
    }
  };
  if (results) { new MutationObserver(imageButtons).observe(results, {childList: true}); imageButtons(); }
})();
