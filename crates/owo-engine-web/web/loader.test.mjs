import assert from "node:assert/strict";
import { bootOwoEngine } from "./loader.js";

// 1. WebGPU path: navigator.gpu.requestAdapter() resolves to an adapter -> game_webgpu.wasm
{
  let loadedJs = null;
  let loadedWasm = null;
  let initWasm = null;
  let booted = null;

  const result = await bootOwoEngine({
    navigator: {
      gpu: {
        requestAdapter: async () => ({ name: "mock-webgpu-adapter" }),
      },
    },
    location: { hash: "#tape=mockpayload" },
    __owoLoadModule: async (jsUrl, wasmUrl) => {
      loadedJs = jsUrl;
      loadedWasm = wasmUrl;
      return {
        default: async (url) => {
          initWasm = url;
        },
        boot_web_shell: (backend, hash) => {
          booted = { backend, hash };
          return { backend, hash };
        },
      };
    },
  });

  assert.equal(result.backend, "webgpu");
  assert.equal(result.wasmUrl, "./game_webgpu.wasm");
  assert.deepEqual(result.shell, { backend: "webgpu", hash: "#tape=mockpayload" });
  assert.equal(loadedJs, "./game_webgpu.js");
  assert.equal(loadedWasm, "./game_webgpu.wasm");
  assert.equal(initWasm, "./game_webgpu.wasm");
  assert.deepEqual(booted, { backend: "webgpu", hash: "#tape=mockpayload" });
}

// 2. Fallback path A: navigator.gpu absent -> game_webgl.wasm
{
  let loadedJs = null;
  let booted = null;

  const result = await bootOwoEngine({
    navigator: {},
    location: { hash: "" },
    __owoLoadModule: async (jsUrl) => {
      loadedJs = jsUrl;
      return {
        default: async () => {},
        boot_web_shell: (backend, hash) => {
          booted = { backend, hash };
        },
      };
    },
  });

  assert.equal(result.backend, "webgl");
  assert.equal(result.wasmUrl, "./game_webgl.wasm");
  assert.equal(loadedJs, "./game_webgl.js");
  assert.deepEqual(booted, { backend: "webgl", hash: "" });
}

// 3. Fallback path B: navigator.gpu.requestAdapter() returns null -> game_webgl.wasm
{
  const result = await bootOwoEngine({
    navigator: {
      gpu: {
        requestAdapter: async () => null,
      },
    },
    location: { hash: "#foo=bar" },
    __owoLoadModule: async () => ({
      default: async () => {},
      boot_web_shell: () => {},
    }),
  });

  assert.equal(result.backend, "webgl");
  assert.equal(result.wasmUrl, "./game_webgl.wasm");
}

// 4. Fallback path C: navigator.gpu.requestAdapter() rejects -> game_webgl.wasm (no uncaught rejection)
{
  const result = await bootOwoEngine({
    navigator: {
      gpu: {
        requestAdapter: async () => {
          throw new Error("GPU adapter disabled");
        },
      },
    },
    location: {},
    __owoLoadModule: async () => ({
      default: async () => {},
      boot_web_shell: () => {},
    }),
  });

  assert.equal(result.backend, "webgl");
  assert.equal(result.wasmUrl, "./game_webgl.wasm");
}

console.log("loader.test.mjs: PASS (4/4 dual-WASM loader scenarios)");
