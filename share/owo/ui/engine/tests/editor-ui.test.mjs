import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { createRequire } from 'node:module';
import { fileURLToPath } from 'node:url';
import test from 'node:test';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const UI_DIR = path.resolve(__dirname, '..');
const REPO_ROOT = path.resolve(UI_DIR, '..', '..', '..', '..');
const require = createRequire(import.meta.url);
const core = require(path.join(UI_DIR, 'editor-core.js'));

function hexToRgb(hex) {
  const clean = hex.replace('#', '');
  return [
    parseInt(clean.slice(0, 2), 16),
    parseInt(clean.slice(2, 4), 16),
    parseInt(clean.slice(4, 6), 16),
  ];
}

function relativeLuminance([r, g, b]) {
  const toLinear = (c) => {
    const s = c / 255;
    return s <= 0.03928 ? s / 12.92 : Math.pow((s + 0.055) / 1.055, 2.4);
  };
  return 0.2126 * toLinear(r) + 0.7152 * toLinear(g) + 0.0722 * toLinear(b);
}

function contrastRatio(hexA, hexB) {
  const l1 = relativeLuminance(hexToRgb(hexA));
  const l2 = relativeLuminance(hexToRgb(hexB));
  const hi = Math.max(l1, l2);
  const lo = Math.min(l1, l2);
  return (hi + 0.05) / (lo + 0.05);
}

// ---------------------------------------------------------------------------
// Tier 1: Unit (< 1 s)
// ---------------------------------------------------------------------------

test('tier1: integer raycast picking and fixed-point gizmo quantization', () => {
  const scene = core.createDefaultScene();
  const ray = {
    origin: { x_bits: 0, y_bits: 0, z_bits: -5 * 65536 },
    direction: { x_bits: 0, y_bits: 0, z_bits: 65536 },
  };
  const hit = core.raycastPickScene(scene, ray);
  assert.ok(hit);
  assert.equal(hit.entity_id, 'hero_sxs');
  assert.equal(hit.distance_bits, 4n * 65536n);

  const hero = scene.entities[0];
  const cmd = core.quantizeGizmoDrag(hero, {
    mode: 'translate',
    axis: 'xz',
    delta_pos: { x_bits: 25000, y_bits: 999999, z_bits: -24000 },
  });
  assert.equal(cmd.op, 'set_transform');
  assert.equal(cmd.transform.position.x_bits, 32768);
  assert.equal(cmd.transform.position.y_bits, 0);
  assert.equal(cmd.transform.position.z_bits, -16384);

  const pal = core.generatePalette256('canyon');
  assert.equal(pal.entries.length, 256);
  assert.equal(pal.preset, 'canyon');

  for (const item of core.MODULAR_KIT) {
    assert.ok(item.tri_count <= 400, `${item.id} exceeds PS1/N64 400 tri budget`);
  }
});

// ---------------------------------------------------------------------------
// Tier 2: Integration (1–5 s)
// ---------------------------------------------------------------------------

test('tier2: strict OWO_UI_STRICT_CSP static audit on share/owo/ui/engine bundle', () => {
  const html = fs.readFileSync(path.join(UI_DIR, 'index.html'), 'utf8');
  const css = fs.readFileSync(path.join(UI_DIR, 'editor.css'), 'utf8');
  const coreJs = fs.readFileSync(path.join(UI_DIR, 'editor-core.js'), 'utf8');
  const uiJs = fs.readFileSync(path.join(UI_DIR, 'editor-ui.js'), 'utf8');

  // ADR-0001 Path B markers present and zero inline script/style or external origins.
  assert.match(html, /data-adr="ADR-0001"/);
  assert.match(html, /data-viewport-path="docked_metal_stage"/);
  assert.doesNotMatch(html, /<script(?![^>]*\bsrc=)[^>]*>/i, 'inline <script> forbidden');
  assert.doesNotMatch(html, /<style\b/i, 'inline <style> forbidden');
  assert.doesNotMatch(html, /\son[a-z]+\s*=/i, 'inline event handlers forbidden');
  assert.doesNotMatch(html, /https?:\/\//i, 'external URLs forbidden in HTML');
  assert.doesNotMatch(css, /https?:\/\//i, 'external URLs forbidden in CSS');

  for (const [name, src] of [
    ['editor-core.js', coreJs],
    ['editor-ui.js', uiJs],
  ]) {
    assert.doesNotMatch(src, /\beval\s*\(/, `${name}: eval forbidden`);
    assert.doesNotMatch(src, /\bnew\s+Function\b/, `${name}: new Function forbidden`);
    assert.doesNotMatch(src, /\.innerHTML\b/, `${name}: innerHTML forbidden`);
    assert.doesNotMatch(src, /\.style\./, `${name}: inline .style mutation forbidden under strict CSP`);
    assert.doesNotMatch(src, /setAttribute\s*\(\s*['"]style['"]/, `${name}: style attribute forbidden`);
    assert.doesNotMatch(src, /https?:\/\//i, `${name}: external URLs forbidden`);
  }
});

test('tier2: all 9 OwO themes pass layout token and WCAG AA contrast checks', () => {
  const themesJson = JSON.parse(
    fs.readFileSync(path.join(REPO_ROOT, '.owo-spec/themes/themes.json'), 'utf8')
  );
  const html = fs.readFileSync(path.join(UI_DIR, 'index.html'), 'utf8');
  const css = fs.readFileSync(path.join(UI_DIR, 'editor.css'), 'utf8');

  assert.equal(themesJson.presets.length, 9);
  assert.equal(core.OWO_THEMES.length, 9);

  // Every theme in themes.json is selectable in index.html and passes AA contrast (>= 4.5:1)
  // for primary text on window, panel, and surface backgrounds.
  for (const preset of themesJson.presets) {
    assert.ok(core.OWO_THEMES.includes(preset.id), `missing preset ${preset.id} in OWO_THEMES`);
    assert.match(
      html,
      new RegExp(`value="${preset.id}"`),
      `theme selector missing option for ${preset.id}`
    );

    const c = preset.colors;
    for (const bgKey of ['bg_window', 'bg_panel', 'bg_surface']) {
      const ratio = contrastRatio(c.text_primary, c[bgKey]);
      assert.ok(
        ratio >= 4.5,
        `theme ${preset.id} primary text on ${bgKey} contrast ${ratio.toFixed(2)} < 4.5`
      );
    }
  }

  // Editor CSS must not hardcode hex colors; all colors come from --owo-* theme tokens.
  assert.doesNotMatch(css, /#[0-9a-fA-F]{3,8}\b/, 'editor.css must use --owo-* theme tokens only');
});

test('tier2: picking, gizmo drag, and inspector mutations round-trip via EditorCommand RPC', async () => {
  const rpcLog = [];
  const session = core.createEditorSession({
    rpcCall: async (endpoint, payload) => {
      rpcLog.push({ endpoint, payload });
      return { ok: true };
    },
  });

  // 1. Pick hero_sxs
  const hit = core.raycastPickScene(session.state.scene, {
    origin: { x_bits: 0, y_bits: 0, z_bits: -5 * 65536 },
    direction: { x_bits: 0, y_bits: 0, z_bits: 65536 },
  });
  assert.equal(hit.entity_id, 'hero_sxs');
  session.state.selectedEntityId = hit.entity_id;

  // 2. Gizmo drag -> EditorCommand -> RPC
  const dragCmd = core.quantizeGizmoDrag(session.selectedEntity(), {
    mode: 'translate',
    axis: 'x',
    delta_pos: { x_bits: 65536, y_bits: 0, z_bits: 0 },
  });
  await session.dispatchCommand(dragCmd);
  assert.equal(session.selectedEntity().transform.position.x_bits, 65536);

  // 3. Inspector edit -> EditorCommand -> RPC
  const inspCmd = core.buildInspectorCommand(
    session.selectedEntity(),
    'components.mesh.palette_index',
    99
  );
  await session.dispatchCommand(inspCmd);
  assert.equal(session.selectedEntity().components.mesh.palette_index, 99);

  // 4. Undo both -> exact initial state
  await session.undo();
  await session.undo();
  assert.equal(session.selectedEntity().transform.position.x_bits, 0);
  assert.equal(session.selectedEntity().components.mesh.palette_index, 24);
  assert.equal(rpcLog.length, 4);
  assert.equal(rpcLog[0].endpoint, '/api/svc/engine/owo_engine_scene_mutate');
});

// ---------------------------------------------------------------------------
// Tier 3: Sim (2–10 s)
// ---------------------------------------------------------------------------

test('tier3: zero-copy 60 Hz HUD Int32Array telemetry and ADR-0001 120 Hz pacing', () => {
  const session = core.createEditorSession();
  const sceneBefore = JSON.stringify(session.state.scene);

  for (let i = 0; i < 600; i += 1) {
    session.syncHudSlots(8200 + (i % 100));
  }

  assert.equal(session.state.hud.length, 40);
  assert.equal(session.state.hud[0], 1);
  assert.equal(session.state.hud[1], 600);
  assert.equal(session.state.hud[11], 0); // 0 over-budget frames at 120 Hz
  assert.notEqual(session.state.hud[16], 0); // live scene digest populated
  assert.equal(JSON.stringify(session.state.scene), sceneBefore);

  // StageRect resize must never double-count ticks or drops, and seq <= 0 must fail closed.
  assert.equal(session.applyStageRect({ seq: 0, width_px: 800, height_px: 600 }), false);
  assert.equal(session.applyStageRect({ seq: 1, width_px: 1024, height_px: 768, backing_scale_milli: 2000, visible: true, mux_frontmost: true }), true);
  assert.equal(session.state.hud[1], 600);
  assert.equal(session.state.hud[11], 0);
});

// ---------------------------------------------------------------------------
// Tier 4: Agent Fuzzing
// ---------------------------------------------------------------------------

test('tier4: fuzz rapid gizmo drags, 9-theme switches, inspector edges, and concurrent MCP updates', async () => {
  let seed = 0x5eed1234;
  const nextRand = () => {
    seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0;
    return seed;
  };

  const session = core.createEditorSession();
  const modes = ['translate', 'rotate', 'scale'];
  const axes = ['x', 'y', 'z', 'xy', 'xz', 'yz', 'all'];

  for (let step = 1; step <= 1000; step += 1) {
    const r = nextRand();
    const kind = r % 5;

    if (kind === 0) {
      // Rapid gizmo drag
      const ent = session.selectedEntity() || session.state.scene.entities[0];
      const cmd = core.quantizeGizmoDrag(ent, {
        mode: modes[r % 3],
        axis: axes[(r >>> 4) % 7],
        delta_pos: { x_bits: ((r & 0xffff) - 32768) * 64, y_bits: 0, z_bits: 0 },
        delta_yaw_bam: (r & 0xffff) << 12,
        delta_scale: { x_bits: 16384, y_bits: -16384, z_bits: 0 },
      });
      await session.dispatchCommand(cmd);
    } else if (kind === 1) {
      // Rapid 9-theme switching
      session.state.theme = core.OWO_THEMES[r % core.OWO_THEMES.length];
      assert.ok(core.OWO_THEMES.includes(session.state.theme));
    } else if (kind === 2) {
      // Adversarial inspector edge values must fail closed cleanly
      const ent = session.selectedEntity() || session.state.scene.entities[0];
      assert.throws(() =>
        core.buildInspectorCommand(ent, 'components.mesh.asset_path', '../escape.glb')
      );
      assert.throws(() =>
        core.buildInspectorCommand(ent, 'components.mesh.palette_index', 999)
      );
      assert.throws(() =>
        core.buildInspectorCommand(ent, 'transform.position.x_bits', 999999999999)
      );
      assert.throws(() =>
        core.buildInspectorCommand(ent, 'transform.position.x_bits', '')
      );
      assert.throws(() =>
        core.buildInspectorCommand(ent, 'transform.position.x_bits', 'abc')
      );
      assert.throws(() =>
        core.buildInspectorCommand(ent, 'transform.position.__proto__', 0)
      );
    } else if (kind === 3) {
      // Concurrent MCP scene_mutate update with newer revision clears stale undo stack
      const nextRev = session.state.revision + 1;
      const accepted = session.applyConcurrentMcpSnapshot({
        revision: nextRev,
        entities: session.state.scene.entities,
      });
      assert.equal(accepted, true);
      assert.equal(session.state.revision, nextRev);
      assert.equal(session.state.undoStack.length, 0);
    } else {
      // StageRect resize + stale sequence rejection
      session.applyStageRect({
        seq: step,
        x_px: r % 1000,
        y_px: (r >>> 8) % 1000,
        width_px: 320 + (r % 2560),
        height_px: 240 + ((r >>> 12) % 1440),
        backing_scale_milli: [1000, 2000, 3000][r % 3],
        visible: (r & 1) === 0,
        mux_frontmost: (r & 2) === 0,
      });
      assert.equal(
        session.applyStageRect({ seq: step - 1, width_px: 100, height_px: 100 }),
        false
      );
    }
  }

  assert.ok(session.state.scene.entities.length >= 1);
  assert.ok(session.state.revision > 0);
});
