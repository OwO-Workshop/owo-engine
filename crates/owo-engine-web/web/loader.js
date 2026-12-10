// OwO Engine thin dual-WASM browser host shim (zero game, physics, replay, or audio synthesis logic).
// Feature-detects navigator.gpu -> game_webgpu.wasm (primary) or game_webgl.wasm (fallback)
// and instantiates raw Rust WASM directly via WebAssembly.instantiateStreaming / instantiate.

const BIOMES = ["Red-Rock", "Dunes", "Alpine Mud", "Glacier"];
const MODES = ["FreeRoam", "Checkpoint", "Jump", "RockCrawl"];
const PRESETS = ["Default", "RockCrawler", "DuneRunner"];
const STEP_MS = 1000 / 60;

// Explicit fail-closed WASM import allowlist (link-time LinkError on any unexpected import,
// runtime Error if a transitive wasm-bindgen placeholder is ever invoked).
const failClosedImport = (mod, fn) => (...args) => {
  throw new Error(`Unexpected WASM import call: ${mod}.${fn}(${args.join(",")})`);
};
const wasmImports = Object.freeze({
  __wbindgen_externref_xform__: Object.freeze({
    __wbindgen_externref_statics_end: failClosedImport("__wbindgen_externref_xform__", "__wbindgen_externref_statics_end"),
    __wbindgen_externref_table_set_null: failClosedImport("__wbindgen_externref_xform__", "__wbindgen_externref_table_set_null"),
    __wbindgen_externref_table_grow: failClosedImport("__wbindgen_externref_xform__", "__wbindgen_externref_table_grow"),
  }),
  __wbindgen_placeholder__: Object.freeze({
    __wbindgen_object_drop_ref: failClosedImport("__wbindgen_placeholder__", "__wbindgen_object_drop_ref"),
    __wbindgen_describe: failClosedImport("__wbindgen_placeholder__", "__wbindgen_describe"),
    __wbg___wbindgen_jspi_spawn_poll_30cbea9b93b9cd24: failClosedImport("__wbindgen_placeholder__", "__wbg___wbindgen_jspi_spawn_poll_30cbea9b93b9cd24"),
    __wbg___wbindgen_throw_4c88d8bf264fd984: (ptr, len) => {
      throw new Error(`WASM throw: ptr=${ptr}, len=${len}`);
    },
  }),
});

async function instantiateWasm(wasmUrl, env) {
  if (typeof env?.__owoLoadWasm === "function") {
    return await env.__owoLoadWasm(wasmUrl);
  }
  const fetchFn = env?.fetch ?? globalThis.fetch;
  if (typeof WebAssembly.instantiateStreaming === "function") {
    try {
      const res = fetchFn(wasmUrl);
      const out = await WebAssembly.instantiateStreaming(res, wasmImports);
      return out.instance;
    } catch (_) {
      // Fallback when server lacks application/wasm MIME or in non-streaming hosts.
    }
  }
  const res = await fetchFn(wasmUrl);
  if (!res.ok) throw new Error(`Failed to fetch ${wasmUrl}: ${res.status}`);
  const bytes = await res.arrayBuffer();
  const out = await WebAssembly.instantiate(bytes, wasmImports);
  return out.instance;
}

function createHostBridge(instance, backend, wasmUrl) {
  const ex = instance.exports;
  const mem = () => ex.memory.buffer;
  const dec = new TextDecoder("utf-8");
  const enc = new TextEncoder();

  const readIo = (len) => {
    if (!len || len < 0) return "";
    return dec.decode(new Uint8Array(mem(), ex.sxs_io_buf_ptr(), len));
  };

  const writeIo = (str) => {
    const bytes = enc.encode(String(str));
    const cap = ex.sxs_io_buf_cap();
    if (bytes.length > cap) return -1;
    new Uint8Array(mem(), ex.sxs_io_buf_ptr(), bytes.length).set(bytes);
    return bytes.length;
  };

  const hud = () => new Int32Array(mem(), ex.sxs_hud_ptr(), ex.sxs_hud_len()).slice();
  const frameRgba = () => new Uint8Array(mem(), ex.sxs_fb_ptr(), ex.sxs_fb_len()).slice();
  const audioPcm = () => new Float32Array(mem(), ex.sxs_audio_ptr(), ex.sxs_audio_len()).slice();

  return {
    backend,
    wasmUrl,
    width: ex.sxs_fb_width(),
    height: ex.sxs_fb_height(),
    sampleRate: ex.sxs_audio_sample_rate(),
    exports: ex,
    hud,
    frameRgba,
    audioPcm,
    reset: () => ex.sxs_reset() === 1,
    step: (inputBits = 0) => ex.sxs_step(inputBits >>> 0) === 1,
    stepAnalog: (steer, throttle, brake, handbrake = 0) =>
      ex.sxs_step_analog(steer | 0, throttle | 0, brake | 0, handbrake ? 1 : 0) === 1,
    render: () => ex.sxs_render() === 1,
    setPreset: (id) => ex.sxs_set_preset(id >>> 0) === 1,
    setMode: (id) => ex.sxs_set_mode(id >>> 0) === 1,
    cycleMode: () => ex.sxs_cycle_mode(),
    setBot: (on) => ex.sxs_set_bot(on ? 1 : 0) === 1,
    getBot: () => ex.sxs_get_bot() === 1,
    getScript: () => readIo(ex.sxs_get_script_source()),
    getLastError: () => readIo(ex.sxs_get_last_error()),
    evalRhai: (source) => {
      const n = writeIo(source);
      if (n < 0) return { ok: false, error: "script exceeds WASM io_buf capacity" };
      const rc = ex.sxs_eval_rhai(n >>> 0);
      return rc === 0 ? { ok: true, error: "" } : { ok: false, error: readIo(ex.sxs_get_last_error()) };
    },
    loadTape: (fragment) => {
      const n = writeIo(fragment);
      if (n < 0) return { ok: false, ticks: 0, error: "tape exceeds WASM io_buf capacity" };
      const ticks = ex.sxs_load_tape(n >>> 0);
      return ticks >= 0
        ? { ok: true, ticks, error: "" }
        : { ok: false, ticks: 0, error: readIo(ex.sxs_get_last_error()) };
    },
    exportTape: () => readIo(ex.sxs_export_tape()),
    observe: () => JSON.parse(readIo(ex.sxs_play_observe()) || "{}"),
    act: (buttons, moveX, moveZ, ticks = 1) => {
      const n = ex.sxs_play_act(buttons >>> 0, moveX | 0, moveZ | 0, ticks >>> 0);
      return JSON.parse(readIo(n) || "{}");
    },
    rewind: (targetTick) => {
      const n = ex.sxs_play_rewind(targetTick >>> 0);
      if (n < 0) return { ok: false, error: readIo(ex.sxs_get_last_error()) };
      return { ok: true, state: JSON.parse(readIo(n) || "{}") };
    },
    stateHashHex: () => readIo(ex.sxs_state_hash_hex()),
    chainHashHex: () => readIo(ex.sxs_chain_hash_hex()),
  };
}

export async function bootOwoEngine(env = globalThis) {
  const gpu = env?.navigator && "gpu" in env.navigator ? env.navigator.gpu : null;
  const adapter = gpu && typeof gpu.requestAdapter === "function"
    ? await gpu.requestAdapter().catch(() => null)
    : null;
  const isWebGpu = Boolean(adapter);
  const backend = isWebGpu ? "webgpu" : "webgl";
  const wasmUrl = isWebGpu ? "./game_webgpu.wasm" : "./game_webgl.wasm";

  const instance = await instantiateWasm(wasmUrl, env);
  if (!instance?.exports?.sxs_init) {
    throw new Error(`WASM module ${wasmUrl} missing sxs_init export`);
  }
  if (instance.exports.sxs_init(isWebGpu ? 1 : 0) !== 1) {
    throw new Error("sxs_init failed");
  }

  const api = createHostBridge(instance, backend, wasmUrl);
  const hash = typeof env?.location?.hash === "string" ? env.location.hash : "";
  if (hash.includes("tape=")) {
    api.loadTape(hash);
  }
  if (env && typeof env === "object") {
    env.__owoSxs = api;
  }

  const doc = env?.document;
  if (!doc || typeof doc.getElementById !== "function") {
    return { backend, wasmUrl, api };
  }

  const byId = (id) => doc.getElementById(id);
  const canvas = byId("owo-canvas");
  const ctx = canvas?.getContext ? canvas.getContext("2d") : null;
  const imgData = ctx ? ctx.createImageData(api.width, api.height) : null;
  const statusEl = byId("owo-status");
  const rhaiArea = byId("owo-rhai-src");
  const audioBtn = byId("btn-audio");

  const setStatus = (msg) => {
    if (statusEl) statusEl.textContent = msg;
  };
  const syncScriptBox = () => {
    if (rhaiArea) rhaiArea.value = api.getScript();
  };
  syncScriptBox();

  // WebAudio PCM playback unlocked on user gesture.
  let audioCtx = null;
  let audioEnabled = false;
  let nextAudioTime = 0;
  const unlockAudio = () => {
    const AC = env.AudioContext || env.webkitAudioContext;
    if (!AC) return;
    if (!audioCtx) audioCtx = new AC({ sampleRate: api.sampleRate });
    if (audioCtx.state === "suspended") audioCtx.resume().catch(() => {});
    audioEnabled = true;
    if (audioBtn) audioBtn.textContent = "Audio: ON";
  };
  // shortcut: per-tick AudioBufferSourceNode scheduling can jitter under tab throttling, upgrade to AudioWorklet for continuous streaming
  const queueAudioFrame = () => {
    if (!audioEnabled || !audioCtx || audioCtx.state !== "running") return;
    const pcm = api.audioPcm();
    let silent = true;
    for (let i = 0; i < pcm.length; i += 8) {
      if (Math.abs(pcm[i]) > 1e-4) { silent = false; break; }
    }
    if (silent) return;
    const buf = audioCtx.createBuffer(1, pcm.length, api.sampleRate);
    buf.copyToChannel(pcm, 0);
    const src = audioCtx.createBufferSource();
    src.buffer = buf;
    src.connect(audioCtx.destination);
    const now = audioCtx.currentTime;
    if (nextAudioTime < now) nextAudioTime = now + 0.01;
    src.start(nextAudioTime);
    nextAudioTime += buf.duration;
  };

  // Keyboard bitmask + hotkeys (disabled while editing Rhai textarea).
  let keyBits = 0;
  const setKeyBit = (code, down) => {
    const bit =
      code === "KeyW" || code === "ArrowUp" ? 1 :
      code === "KeyS" || code === "ArrowDown" ? 2 :
      code === "KeyA" || code === "ArrowLeft" ? 4 :
      code === "KeyD" || code === "ArrowRight" ? 8 :
      code === "Space" ? 16 : 0;
    if (!bit) return false;
    keyBits = down ? (keyBits | bit) : (keyBits & ~bit);
    return true;
  };

  const copyTape = async () => {
    const frag = api.exportTape();
    if (!frag) return setStatus("No tape recorded yet");
    if (env.location) env.location.hash = frag;
    const url = env.location?.href ?? frag;
    try {
      await env.navigator?.clipboard?.writeText(url);
      setStatus(`Copied #tape= URL (${frag.length} chars)`);
    } catch (_) {
      setStatus(`Updated URL hash (${frag.length} chars)`);
    }
  };

  const onAction = {
    preset1: () => { api.setPreset(1); syncScriptBox(); setStatus("Preset: Rock Crawler"); },
    preset2: () => { api.setPreset(2); syncScriptBox(); setStatus("Preset: Dune Runner"); },
    bot: () => { const on = !api.getBot(); api.setBot(on); syncScriptBox(); setStatus(`Bot: ${on ? "ON" : "OFF"}`); },
    mode: () => { const m = api.cycleMode(); setStatus(`Mode: ${MODES[m] ?? m}`); },
    reset: () => { api.reset(); setStatus("Reset"); },
    tape: () => { void copyTape(); },
  };

  byId("btn-preset-1")?.addEventListener("click", () => { unlockAudio(); onAction.preset1(); });
  byId("btn-preset-2")?.addEventListener("click", () => { unlockAudio(); onAction.preset2(); });
  byId("btn-bot")?.addEventListener("click", () => { unlockAudio(); onAction.bot(); });
  byId("btn-mode")?.addEventListener("click", () => { unlockAudio(); onAction.mode(); });
  byId("btn-reset")?.addEventListener("click", () => { unlockAudio(); onAction.reset(); });
  byId("btn-tape")?.addEventListener("click", () => { onAction.tape(); });
  byId("btn-audio")?.addEventListener("click", () => {
    if (audioEnabled) {
      audioEnabled = false;
      if (audioBtn) audioBtn.textContent = "Audio: OFF";
    } else {
      unlockAudio();
    }
  });
  byId("btn-rhai-apply")?.addEventListener("click", () => {
    if (!rhaiArea) return;
    const res = api.evalRhai(rhaiArea.value);
    setStatus(res.ok ? "Rhai hot-reload applied" : `LKG kept — ${res.error}`);
  });
  byId("btn-rhai-sync")?.addEventListener("click", () => { syncScriptBox(); setStatus("Synced active script"); });

  env.addEventListener?.("keydown", (e) => {
    if (doc.activeElement === rhaiArea) return;
    if (setKeyBit(e.code, true)) { e.preventDefault(); unlockAudio(); return; }
    if (e.repeat) return;
    if (e.code === "Digit1") onAction.preset1();
    else if (e.code === "Digit2") onAction.preset2();
    else if (e.code === "KeyB") onAction.bot();
    else if (e.code === "KeyM") onAction.mode();
    else if (e.code === "KeyR") onAction.reset();
    else if (e.code === "KeyT") onAction.tape();
  });
  env.addEventListener?.("keyup", (e) => { setKeyBit(e.code, false); });
  env.addEventListener?.("blur", () => { keyBits = 0; });
  env.addEventListener?.("hashchange", () => {
    const h = env.location?.hash ?? "";
    if (h.includes("tape=")) {
      const r = api.loadTape(h);
      setStatus(r.ok ? `Loaded #tape= ghost (${r.ticks} ticks)` : `Invalid #tape=: ${r.error}`);
    }
  });

  const pollGamepad = () => {
    const pads = env.navigator?.getGamepads ? env.navigator.getGamepads() : null;
    const gp = pads ? Array.from(pads).find((p) => p && p.connected) : null;
    if (!gp) return null;
    const steer = Math.abs(gp.axes[0] ?? 0) > 0.08 ? Math.round((gp.axes[0] ?? 0) * 1000) : 0;
    const rt = Math.round((gp.buttons[7]?.value ?? 0) * 1000);
    const lt = Math.round((gp.buttons[6]?.value ?? 0) * 1000);
    const hb = gp.buttons[0]?.pressed || gp.buttons[1]?.pressed ? 1 : 0;
    if (steer || rt || lt || hb) return { steer, rt, lt, hb };
    return null;
  };

  const updateHudDom = () => {
    const h = api.hud();
    const speedKmh = ((h[5] ?? 0) * 0.0036).toFixed(1);
    const setText = (id, val) => { const el = byId(id); if (el) el.textContent = String(val); };
    setText("hud-speed", speedKmh);
    setText("hud-biome", BIOMES[h[27] ?? 0] ?? "?");
    setText("hud-mode", MODES[h[24] ?? 0] ?? "?");
    setText("hud-preset", PRESETS[h[25] ?? 0] ?? "?");
    setText("hud-cp", h[7] ?? 0);
    setText("hud-lap", h[6] ?? 0);
    setText("hud-score", h[3] ?? 0);
    setText("hud-bot", api.getBot() ? "ON" : "OFF");
    setText("hud-ghost", ((h[8] ?? 0) & (1 << 18)) ? "SYNC" : "OFF");
    setText("hud-tick", h[1] >>> 0);
  };

  let lastTs = 0;
  let accMs = 0;
  const frame = (ts) => {
    if (!lastTs) lastTs = ts;
    accMs = Math.min(accMs + Math.max(0, ts - lastTs), STEP_MS * 4);
    lastTs = ts;
    let stepped = false;
    while (accMs >= STEP_MS) {
      const gp = pollGamepad();
      if (gp) api.stepAnalog(gp.steer, gp.rt, gp.lt, gp.hb);
      else api.step(keyBits);
      queueAudioFrame();
      accMs -= STEP_MS;
      stepped = true;
    }
    if (stepped) {
      api.render();
      if (ctx && imgData) {
        imgData.data.set(new Uint8Array(api.exports.memory.buffer, api.exports.sxs_fb_ptr(), api.exports.sxs_fb_len()));
        ctx.putImageData(imgData, 0, 0);
      }
      updateHudDom();
    }
    env.requestAnimationFrame?.(frame);
  };
  if (ctx && imgData) {
    imgData.data.set(api.frameRgba());
    ctx.putImageData(imgData, 0, 0);
  }
  updateHudDom();
  env.requestAnimationFrame?.(frame);

  return { backend, wasmUrl, api };
}
