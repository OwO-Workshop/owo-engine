// Strict-CSP external boot entry for OwO Engine dual-WASM web shell.
import { bootOwoEngine } from "./loader.js";

bootOwoEngine().catch((err) => {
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
