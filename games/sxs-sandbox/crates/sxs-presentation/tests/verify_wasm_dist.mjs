#!/usr/bin/env node
// Real compiled-WASM Tier 2 (Integration), Tier 3 (Sim bit-exact parity), and Tier 4 (Fuzz)
// verification against an assembled dist/ produced by ./scripts/build-sxs-web-dist.sh.
// Usage: node games/sxs-sandbox/crates/sxs-presentation/tests/verify_wasm_dist.mjs <dist_dir>

import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { pathToFileURL } from "node:url";

const distDir = process.argv[2];
if (!distDir) {
  console.error("Usage: node verify_wasm_dist.mjs <dist_dir>");
  process.exit(2);
}

// Canonical native 180-tick driver_bot.rhai hashes (cross-checked in game_07_browser_4tier.rs).
const EXPECTED_BOT_180_STATE_HASH =
  "48dd7a0c9f39ba7632b329d1210a4d7a48780130fece11b725d2b18f5d31ab10";
const EXPECTED_BOT_180_CHAIN_HASH =
  "26f31306a63ed3d20279d7a7d72f20b332d5f0443472f14bb251827b5d96d1c9";

const { bootOwoEngine } = await import(pathToFileURL(path.join(distDir, "loader.js")).href);

const makeEnv = (withWebGpu) => ({
  navigator: withWebGpu
    ? { gpu: { requestAdapter: async () => ({ name: "node-webgpu" }) } }
    : {},
  location: { hash: "" },
  fetch: async (url) => {
    const rel = url.replace(/^\.\//, "");
    const buf = fs.readFileSync(path.join(distDir, rel));
    return {
      ok: true,
      status: 200,
      arrayBuffer: async () => buf.buffer.slice(buf.byteOffset, buf.byteOffset + buf.byteLength),
    };
  },
});

for (const withGpu of [true, false]) {
  const env = makeEnv(withGpu);
  const { backend, wasmUrl, api } = await bootOwoEngine(env);
  assert.equal(backend, withGpu ? "webgpu" : "webgl");
  assert.equal(wasmUrl, withGpu ? "./game_webgpu.wasm" : "./game_webgl.wasm");
  assert.equal(env.__owoSxs, api);

  // Tier 2: 120 ticks with keyboard/agent inputs, non-empty RGBA frames, custom Rhai hot-reload,
  // LKG retention, driver_bot toggle, and #tape= export/reload.
  const t0 = performance.now();
  for (let i = 0; i < 120; i++) {
    assert.equal(api.step(1), true);
    assert.equal(api.render(), true);
  }
  const elapsedMs = performance.now() - t0;

  const fb = api.frameRgba();
  assert.equal(fb.length, 320 * 180 * 4);
  const colors = new Set();
  for (let i = 0; i < fb.length; i += 4) {
    assert.equal(fb[i + 3], 255);
    colors.add((fb[i] << 16) | (fb[i + 1] << 8) | fb[i + 2]);
  }
  assert(colors.size > 20, `expected >20 distinct colors, got ${colors.size}`);

  const obs120 = api.observe();
  assert.equal(obs120.tick, 120);
  const tape = api.exportTape();
  assert(tape.startsWith("#tape="), "exported tape must start with #tape=");

  // Agent play_act + play_rewind round-trip.
  const hashAt120 = api.chainHashHex();
  const afterAct = api.act(0, 0, 32767, 15);
  assert.equal(afterAct.tick, 135);
  const rew = api.rewind(120);
  assert.equal(rew.ok, true);
  assert.equal(rew.state.tick, 120);
  assert.equal(api.chainHashHex(), hashAt120);

  // Rhai hot-reload + LKG retention on syntax error.
  const okScript = api.evalRhai(
    'fn on_init(q, c) { c.emit("sxs.hud_user", #{ slot: 12, value: 909 }); } ' +
      'fn on_tick(q, c) { c.emit("sxs.hud_user", #{ slot: 12, value: 909 }); }'
  );
  assert.equal(okScript.ok, true);
  api.step(0);
  assert.equal(api.hud()[36], 909);

  const badScript = api.evalRhai("fn on_tick( { broken syntax");
  assert.equal(badScript.ok, false);
  assert(badScript.error.length > 0, "error string must be surfaced via sxs_get_last_error");
  api.step(0);
  assert.equal(api.hud()[36], 909, "LKG AST must be retained");

  // Tier 3: Bit-exact WASM cdylib vs native sxs-sandbox parity under driver_bot.rhai.
  assert.equal(api.setBot(true), true);
  assert.equal(api.reset(), true);
  const ghostLoad = api.loadTape(tape);
  assert.equal(ghostLoad.ok, true);
  assert.equal(ghostLoad.ticks, 120);

  for (let i = 0; i < 180; i++) {
    assert.equal(api.step(0), true);
  }
  assert.equal(api.stateHashHex(), EXPECTED_BOT_180_STATE_HASH);
  assert.equal(api.chainHashHex(), EXPECTED_BOT_180_CHAIN_HASH);

  // Tier 4: Fuzz malformed Rhai, corrupt #tape=, OOB WASM lengths, invalid IDs & rapid toggles.
  assert.equal(api.exports.sxs_eval_rhai(0xffffffff), -1);
  assert(api.getLastError().length > 0);
  assert.equal(api.exports.sxs_load_tape(0xffffffff), -1);
  assert(api.getLastError().length > 0);
  assert.equal(api.exports.sxs_set_preset(99), 0);
  assert.equal(api.exports.sxs_set_mode(99), 0);
  const badRew = api.rewind(999999);
  assert.equal(badRew.ok, false);
  assert(badRew.error.length > 0);

  for (const bad of ["", "let f = 1.5;", "while true {}", "fn on_init(q, c) { nope(); }"]) {
    api.evalRhai(bad);
    assert.equal(api.step(1), true);
  }
  for (const badTape of ["", "#tape=", "#tape=!!!", "#tape=AAAA\0BBBB"]) {
    assert.equal(api.loadTape(badTape).ok, false);
    assert.equal(api.step(2), true);
  }
  for (let i = 0; i < 20; i++) {
    api.setPreset(i % 3);
    api.setMode(i % 4);
    api.setBot(i % 2 === 0);
    assert.equal(api.step(i & 0x1f), true);
    assert.equal(api.render(), true);
  }

  console.log(
    `verify_wasm_dist.mjs [${backend}]: PASS (120t=${elapsedMs.toFixed(1)}ms, colors=${colors.size}, parity=${EXPECTED_BOT_180_STATE_HASH.slice(0, 12)}...)`
  );
}
