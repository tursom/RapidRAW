/* TEST INSTRUMENTATION ONLY. Inject AFTER bridge-config.js into the test dist/index.html.
 * No fs plugin, eval, arbitrary selector/action, OS input, or native picker claim.
 */
(() => {
  "use strict";
  const cfg = window.__TASK75_CONFIG__;
  if (!cfg || window.__TASK75_BRIDGE__) return;
  const native = window.__TAURI_INTERNALS__;
  if (!native || native.metadata?.currentWindow?.label !== "main") return;
  if (!/^http:\/\/127\.0\.0\.1:\d+\/[a-f0-9]{64}$/.test(cfg.endpoint)) return;
  window.__TASK75_BRIDGE__ = true;
  const boot = crypto.randomUUID ? crypto.randomUUID() :
    Array.from(crypto.getRandomValues(new Uint8Array(24)), n => n.toString(16).padStart(2, "0")).join("");
  const pause = ms => new Promise(resolve => setTimeout(resolve, ms));
  const calls = new Set([
    "plugin:app|identifier", "frontend_ready", "storage_location_info",
    "storage_location_prepare", "storage_location_start", "storage_location_cleanup",
    "storage_location_cancel", "open_viewer_window", "close_viewer_window",
    "get_viewer_info", "plugin:process|exit"
  ]);
  async function request(route, data) {
    const controller = new AbortController();
    const timer = setTimeout(() => controller.abort(), 10000);
    try {
      const reply = await fetch(cfg.endpoint + route, {
        method: "POST", mode: "cors", credentials: "omit", cache: "no-store",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ boot, ...data }), signal: controller.signal
      });
      if (!reply.ok) throw new Error("control HTTP " + reply.status);
      return await reply.json();
    } finally { clearTimeout(timer); }
  }
  function visible(el) { return !!(el.getClientRects().length && getComputedStyle(el).visibility !== "hidden"); }
  function snapshot() {
    const thumbnails = [...document.querySelectorAll('[data-bench-id="thumbnail"]')];
    return {
      boot, url: location.href, title: document.title,
      inputProvenance: "untrusted synthetic DOM input; not native UI/picker proof",
      bodyText: (document.body?.innerText || "").slice(0, 12000),
      thumbnails: thumbnails.length,
      visibleThumbnails: thumbnails.filter(visible).length,
      buttons: [...document.querySelectorAll("button")].filter(visible).slice(0, 60)
        .map(el => ({ text: el.innerText, title: el.title, disabled: el.disabled })),
      images: [...document.images].filter(el => !el.dataset.task75Probe).slice(0, 100).map(el => ({
        src: el.currentSrc || el.src, alt: el.alt, complete: el.complete,
        naturalWidth: el.naturalWidth, naturalHeight: el.naturalHeight, visible: visible(el),
        inThumbnail: !!el.closest('[data-bench-id="thumbnail"]'),
        rect: { width: el.getBoundingClientRect().width, height: el.getBoundingClientRect().height }
      })),
      canvases: [...document.querySelectorAll("canvas")].slice(0, 12).map(el => ({
        width: el.width, height: el.height, visible: visible(el)
      }))
    };
  }
  async function action(name, args) {
    if (name === "snapshot") return snapshot();
    if (name === "continueSession") {
      const buttons = [...document.querySelectorAll("button")].filter(el =>
        visible(el) && !el.disabled && el.innerText.trim() === "Continue Session");
      if (buttons.length !== 1) throw new Error("Expected one actual Continue Session button");
      buttons[0].click();
      return { action: name, isTrusted: false };
    }
    if (name === "doubleClickThumbnail") {
      const el = [...document.querySelectorAll('[data-bench-id="thumbnail"]')].find(visible);
      if (!el) throw new Error("No actual thumbnail to double click");
      el.scrollIntoView({ block: "center" });
      el.dispatchEvent(new MouseEvent("click", { bubbles: true, detail: 1, button: 0 }));
      el.dispatchEvent(new MouseEvent("dblclick", { bubbles: true, detail: 2, button: 0 }));
      return { action: name, isTrusted: false };
    }
    if (name === "assetProbe") {
      if (typeof args.path !== "string" || !args.path.startsWith("/")) throw new Error("Absolute owned probe path required");
      document.querySelectorAll("[data-task75-probe]").forEach(el => el.remove());
      const image = new Image();
      image.dataset.task75Probe = "instrumented-asset-protocol-check";
      image.style.cssText = "position:fixed;left:-2000px;width:640px;height:480px";
      const src = native.convertFileSrc(args.path, "asset");
      const result = await new Promise((resolve, reject) => {
        const timer = setTimeout(() => { image.remove(); reject(new Error("Asset protocol image timeout")); }, 20000);
        image.onload = () => { clearTimeout(timer); resolve({ path: args.path, src,
          naturalWidth: image.naturalWidth, naturalHeight: image.naturalHeight,
          instrumentation: "explicit generated image via unchanged native asset protocol" }); };
        image.onerror = () => { clearTimeout(timer); image.remove(); reject(new Error("Asset protocol load failed: " + src)); };
        document.body.appendChild(image);
        image.src = src;
      });
      return result;
    }
    throw new Error("DOM action not allowed");
  }
  async function dispatch(command) {
    const { id, kind, name, args = {}, detached = false } = command;
    if ((kind !== "invoke" || !calls.has(name)) &&
        !(kind === "dom" && ["snapshot", "continueSession", "doubleClickThumbnail", "assetProbe"].includes(name)))
      throw new Error("Command not allowed");
    // ACK reaches the supervisor BEFORE invoking commands which can destroy this WebView.
    // Never retry a dispatched command, even when its result connection is lost.
    await request("/result", { id, state: "accepted" });
    const perform = async () => {
      try {
        const value = kind === "invoke" ? await native.invoke(name, args) : await action(name, args);
        await request("/result", { id, state: "resolved", value: value ?? null });
      } catch (error) {
        await request("/result", { id, state: "rejected", error: String(error) }).catch(() => {});
      }
    };
    if (detached) void perform(); else await perform();
  }
  async function run() {
    while (!document.body) await pause(100);
    const hello = { label: "main", url: location.href, instrumentation: "task75-test-only-http-bridge" };
    while (true) {
      try { await request("/hello", hello); break; } catch (_) { await pause(500); }
    }
    while (true) {
      try {
        const next = await request("/next", {});
        if (next.command) await dispatch(next.command);
        else await pause(250);
      } catch (_) { await pause(500); }
    }
  }
  void run();
})();
