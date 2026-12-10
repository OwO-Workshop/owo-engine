// OwO Engine dual-WASM boot shim (~10 lines): WebGPU primary, WebGL2 fallback.
// Zero game logic, HUD, asset/replay, or timeline code (100% in compiled Rust WASM).
export async function bootOwoEngine(env = globalThis) {
  const gpu = env?.navigator && "gpu" in env.navigator ? env.navigator.gpu : null;
  const adapter = gpu && typeof gpu.requestAdapter === "function" ? await gpu.requestAdapter().catch(() => null) : null;
  const isWebGpu = Boolean(adapter);
  const wasmUrl = isWebGpu ? "./game_webgpu.wasm" : "./game_webgl.wasm";
  const mod = typeof env?.__owoLoadModule === "function"
    ? await env.__owoLoadModule(isWebGpu ? "./game_webgpu.js" : "./game_webgl.js", wasmUrl)
    : await (isWebGpu ? import("./game_webgpu.js") : import("./game_webgl.js"));
  if (mod && typeof mod.default === "function") await mod.default(wasmUrl);
  const hash = typeof env?.location?.hash === "string" ? env.location.hash : "";
  const shell = mod && typeof mod.boot_web_shell === "function" ? mod.boot_web_shell(isWebGpu ? "webgpu" : "webgl", hash) : null;
  return { backend: isWebGpu ? "webgpu" : "webgl", wasmUrl, shell };
}
