import assert from "node:assert/strict";
import { bootOwoEngine } from "./loader.js";

function createMockWasmInstance() {
  const memory = new WebAssembly.Memory({ initial: 4 });
  const fbPtr = 1024;
  const fbLen = 320 * 180 * 4;
  const hudPtr = 64;
  const hudLen = 40;
  const audioPtr = 512;
  const audioLen = 735;
  const ioPtr = 250000;
  const ioCap = 8192;

  const state = {
    initBackend: null,
    ticks: 0,
    preset: 0,
    mode: 1,
    bot: 0,
    script: "fn on_init(q, cmds) {}",
    loadedTape: "",
    lastError: "",
  };

  const enc = new TextEncoder();
  const dec = new TextDecoder("utf-8");
  const writeIo = (s) => {
    const b = enc.encode(s);
    new Uint8Array(memory.buffer, ioPtr, b.length).set(b);
    return b.length;
  };
  const readIo = (len) => dec.decode(new Uint8Array(memory.buffer, ioPtr, len));

  return {
    state,
    instance: {
      exports: {
        memory,
        sxs_init: (backendId) => { state.initBackend = backendId; return 1; },
        sxs_reset: () => { state.ticks = 0; return 1; },
        sxs_step: () => { state.ticks += 1; return 1; },
        sxs_step_analog: () => { state.ticks += 1; return 1; },
        sxs_render: () => 1,
        sxs_fb_width: () => 320,
        sxs_fb_height: () => 180,
        sxs_fb_ptr: () => fbPtr,
        sxs_fb_len: () => fbLen,
        sxs_hud_ptr: () => hudPtr,
        sxs_hud_len: () => hudLen,
        sxs_audio_sample_rate: () => 44100,
        sxs_audio_ptr: () => audioPtr,
        sxs_audio_len: () => audioLen,
        sxs_io_buf_ptr: () => ioPtr,
        sxs_io_buf_cap: () => ioCap,
        sxs_set_preset: (id) => { state.preset = id; return 1; },
        sxs_set_mode: (id) => { state.mode = id; return 1; },
        sxs_cycle_mode: () => { state.mode = (state.mode + 1) % 4; return state.mode; },
        sxs_set_bot: (on) => { state.bot = on ? 1 : 0; return 1; },
        sxs_get_bot: () => state.bot,
        sxs_eval_rhai: (len) => {
          const src = readIo(len);
          if (src.includes("SYNTAX_ERR")) {
            state.lastError = "syntax error";
            return -1;
          }
          state.script = src;
          state.lastError = "";
          return 0;
        },
        sxs_get_script_source: () => writeIo(state.script),
        sxs_get_last_error: () => writeIo(state.lastError),
        sxs_load_tape: (len) => {
          state.loadedTape = readIo(len);
          return state.loadedTape.startsWith("#tape=") ? 42 : -1;
        },
        sxs_export_tape: () => writeIo("#tape=mockexport"),
        sxs_play_observe: () => writeIo(JSON.stringify({ tick: state.ticks, mode: state.mode })),
        sxs_play_act: (_b, _x, _z, ticks) => {
          state.ticks += ticks;
          return writeIo(JSON.stringify({ tick: state.ticks, mode: state.mode }));
        },
        sxs_play_rewind: (targetTick) => {
          if (targetTick > state.ticks) {
            state.lastError = "out of range";
            return -1;
          }
          state.ticks = targetTick;
          return writeIo(JSON.stringify({ tick: state.ticks, mode: state.mode }));
        },
        sxs_state_hash_hex: () => writeIo("a".repeat(64)),
        sxs_chain_hash_hex: () => writeIo("b".repeat(64)),
      },
    },
  };
}

// 1. WebGPU path: navigator.gpu.requestAdapter() resolves -> game_webgpu.wasm + #tape= + __owoSxs
{
  let loadedWasm = null;
  const mock = createMockWasmInstance();
  const env = {
    navigator: {
      gpu: {
        requestAdapter: async () => ({ name: "mock-webgpu-adapter" }),
      },
    },
    location: { hash: "#tape=mockpayload" },
    __owoLoadWasm: async (wasmUrl) => {
      loadedWasm = wasmUrl;
      return mock.instance;
    },
  };

  const result = await bootOwoEngine(env);
  assert.equal(result.backend, "webgpu");
  assert.equal(result.wasmUrl, "./game_webgpu.wasm");
  assert.equal(loadedWasm, "./game_webgpu.wasm");
  assert.equal(mock.state.initBackend, 1);
  assert.equal(mock.state.loadedTape, "#tape=mockpayload");
  assert.equal(env.__owoSxs, result.api);

  const obs = env.__owoSxs.act(0, 0, 32767, 10);
  assert.equal(obs.tick, 10);
  const rew = env.__owoSxs.rewind(4);
  assert.equal(rew.ok, true);
  assert.equal(rew.state.tick, 4);
  assert.equal(env.__owoSxs.evalRhai("fn on_tick(q, c) {}").ok, true);
  assert.equal(env.__owoSxs.evalRhai("SYNTAX_ERR").ok, false);
  assert.equal(env.__owoSxs.exportTape(), "#tape=mockexport");
  assert.equal(env.__owoSxs.stateHashHex().length, 64);
  assert.equal(env.__owoSxs.chainHashHex().length, 64);
}

// 2. Fallback path A: navigator.gpu absent -> game_webgl.wasm
{
  let loadedWasm = null;
  const mock = createMockWasmInstance();
  const result = await bootOwoEngine({
    navigator: {},
    location: { hash: "" },
    __owoLoadWasm: async (wasmUrl) => {
      loadedWasm = wasmUrl;
      return mock.instance;
    },
  });

  assert.equal(result.backend, "webgl");
  assert.equal(result.wasmUrl, "./game_webgl.wasm");
  assert.equal(loadedWasm, "./game_webgl.wasm");
  assert.equal(mock.state.initBackend, 0);
}

// 3. Fallback path B: navigator.gpu.requestAdapter() returns null -> game_webgl.wasm
{
  const mock = createMockWasmInstance();
  const result = await bootOwoEngine({
    navigator: {
      gpu: {
        requestAdapter: async () => null,
      },
    },
    location: { hash: "#foo=bar" },
    __owoLoadWasm: async () => mock.instance,
  });

  assert.equal(result.backend, "webgl");
  assert.equal(result.wasmUrl, "./game_webgl.wasm");
  assert.equal(mock.state.loadedTape, "");
}

// 4. Fallback path C: navigator.gpu.requestAdapter() rejects -> game_webgl.wasm (no uncaught rejection)
{
  const mock = createMockWasmInstance();
  const result = await bootOwoEngine({
    navigator: {
      gpu: {
        requestAdapter: async () => {
          throw new Error("GPU adapter disabled");
        },
      },
    },
    location: {},
    __owoLoadWasm: async () => mock.instance,
  });

  assert.equal(result.backend, "webgl");
  assert.equal(result.wasmUrl, "./game_webgl.wasm");
}

// 5. Fail-closed WASM import allowlist: unexpected import triggers LinkError
{
  // Minimal valid WASM module: (module (import "evil" "fn" (func)))
  const rogueWasm = new Uint8Array([
    0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00,
    0x01, 0x04, 0x01, 0x60, 0x00, 0x00,
    0x02, 0x0b, 0x01, 0x04, 0x65, 0x76, 0x69, 0x6c, 0x02, 0x66, 0x6e, 0x00, 0x00,
  ]);
  await assert.rejects(
    () =>
      bootOwoEngine({
        navigator: {},
        location: {},
        fetch: async () => ({ ok: true, arrayBuffer: async () => rogueWasm.buffer }),
      }),
    (err) => err instanceof TypeError || err instanceof WebAssembly.LinkError,
  );
}

console.log("loader.test.mjs: PASS (5/5 dual-WASM direct-instantiate scenarios)");
