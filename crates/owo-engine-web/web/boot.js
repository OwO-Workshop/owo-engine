// Strict-CSP external boot entry for OwO Engine dual-WASM web shell.
import { bootOwoEngine } from "./loader.js";

const LIGHT_THEMES = new Set(["slate_light", "monochrome_light"]);
let activeApi = null;

function setText(id, val) {
  const el = document.getElementById(id);
  if (el) el.textContent = String(val);
}

function refreshWasmTelemetry() {
  if (!activeApi) return;
  setText("wasm-state-hash", activeApi.stateHashHex().slice(0, 16));
  setText("wasm-chain-hash", activeApi.chainHashHex().slice(0, 16));
}

function initWebTabs() {
  const docEl = document.documentElement;
  const params = new URLSearchParams(location.search);
  const embeddedFlag = params.get("embedded");
  if (
    docEl.getAttribute("data-owo-embedded") === "true" ||
    embeddedFlag === "1" ||
    embeddedFlag === "true" ||
    location.protocol === "owo-ui:"
  ) {
    docEl.setAttribute("data-owo-embedded", "true");
  }

  const theme = params.get("theme") || docEl.getAttribute("data-owo-theme") || "";
  if (theme) {
    docEl.setAttribute("data-owo-theme", theme);
    const meta = document.querySelector('meta[name="color-scheme"]');
    if (meta) meta.setAttribute("content", LIGHT_THEMES.has(theme) ? "light" : "dark");
  }

  const tabs = Array.from(document.querySelectorAll("[data-web-tab]"));
  const panels = Array.from(document.querySelectorAll("[data-web-panel]"));
  const pill = document.getElementById("owo-tab-pill");

  const setTab = (tabId) => {
    const valid = tabs.some((t) => t.getAttribute("data-web-tab") === tabId) ? tabId : "viewport";
    for (const t of tabs) {
      const active = t.getAttribute("data-web-tab") === valid;
      t.classList.toggle("is-active", active);
      t.setAttribute("aria-selected", String(active));
      t.setAttribute("tabindex", active ? "0" : "-1");
    }
    for (const p of panels) {
      p.hidden = p.getAttribute("data-web-panel") !== valid;
    }
    if (pill) {
      pill.textContent =
        valid === "viewport" ? "60.0 FPS · PS1/N64" :
        valid === "scripts" ? "Rhai (no_float)" :
        valid === "shaders" ? "WGSL · 15-BIT" : "WASM · Dual";
    }
    if (valid === "wasm") refreshWasmTelemetry();
  };

  for (const tab of tabs) {
    tab.addEventListener("click", () => setTab(tab.getAttribute("data-web-tab")));
    tab.addEventListener("keydown", (evt) => {
      const idx = tabs.indexOf(tab);
      let next = null;
      if (evt.key === "ArrowRight") next = (idx + 1) % tabs.length;
      else if (evt.key === "ArrowLeft") next = (idx - 1 + tabs.length) % tabs.length;
      else if (evt.key === "Home") next = 0;
      else if (evt.key === "End") next = tabs.length - 1;
      if (next === null) return;
      evt.preventDefault();
      evt.stopPropagation();
      setTab(tabs[next].getAttribute("data-web-tab"));
      tabs[next].focus();
    });
  }
  setTab(params.get("tab") || "viewport");
}

initWebTabs();

bootOwoEngine()
  .then((res) => {
    activeApi = res.api;
    setText("wasm-backend", res.backend);
    setText("wasm-url", res.wasmUrl);
    refreshWasmTelemetry();
  })
  .catch((err) => {
    setText("wasm-backend", "unavailable");
    const status = document.getElementById("owo-boot-status");
    if (status) {
      const detail =
        err && typeof err.message === "string" && err.message
          ? err.message
          : "WASM module unavailable";
      status.textContent = `OwO Engine — Unable to start WebAssembly runtime (${detail}). Build the WASM bundle before opening.`;
      status.hidden = false;
    }
  });
