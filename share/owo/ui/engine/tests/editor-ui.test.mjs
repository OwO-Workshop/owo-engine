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
const uiHelpers = require(path.join(UI_DIR, 'editor-ui.js'));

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

  // Every theme in themes.json is registered in core.OWO_THEMES and passes AA contrast (>= 4.5:1)
  // for primary text on window, panel, and surface backgrounds.
  for (const preset of themesJson.presets) {
    assert.ok(core.OWO_THEMES.includes(preset.id), `missing preset ${preset.id} in OWO_THEMES`);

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

// ---------------------------------------------------------------------------
// EDIT-03 4-Tier Verification (PIE, Scrubber, Bisect, Approvals, Agent Mirror)
// ---------------------------------------------------------------------------

test('tier1 (EDIT-03): PIE snapshot/restore, +1/-1 stepping, Scrubber seek, Bisect, and Pillar 5 Approvals', () => {
  const session = core.createEditorSession();
  const initialHash = core.computeSceneHashHex(session.state.scene);

  // PIE start -> +1/+1 -> -1 -> +1 -> stop & restore exact hash.
  assert.throws(() => session.pie.stepBackward());
  const started = session.pie.startPlay();
  assert.equal(started.mode, 'playing');
  assert.equal(started.pre_play_hash, initialHash);
  assert.throws(() => session.pie.stepBackward());

  const r1 = session.pie.stepForward({ move_x: 16384, move_z: 32768, buttons: 1 });
  const r2 = session.pie.stepForward({ move_x: -8192, move_z: 16384, buttons: 0 });
  assert.equal(r1.tick, 1);
  assert.equal(r2.tick, 2);
  assert.notEqual(r1.state_hash, initialHash);

  const back1 = session.pie.stepBackward();
  assert.equal(back1.tick, 1);
  assert.equal(back1.state_hash, r1.state_hash);
  assert.equal(session.pie.state.mode, 'paused');

  const r2Again = session.pie.stepForward({ move_x: -8192, move_z: 16384, buttons: 0 });
  assert.equal(r2Again.state_hash, r2.state_hash);
  assert.equal(r2Again.chain_hash, r2.chain_hash);

  const restore = session.pie.stopAndRestore();
  assert.equal(restore.exact_match, true);
  assert.equal(restore.restored_tick, 0);
  assert.equal(restore.restored_hash, initialHash);
  assert.equal(core.computeSceneHashHex(session.state.scene), initialHash);

  // Replay Scrubber seek math + Bisect diff view.
  const timeline = [];
  for (let i = 0; i < 64; i += 1) {
    timeline.push({ move_x: ((i % 4) - 1) * 4096, move_z: 8192, buttons: i % 5 === 0 ? 1 : 0 });
  }
  const scrubber = core.createReplayScrubber(session.state.scene, timeline, { snapshotCapacity: 16 });
  assert.throws(() => scrubber.seek(65));
  const s12a = scrubber.seek(12);
  const s55 = scrubber.seek(55);
  const s12b = scrubber.seek(12);
  assert.equal(s12a.state_hash, s12b.state_hash);
  assert.equal(s55.ticks_replayed, 0);

  const identical = scrubber.runBisect(null);
  assert.equal(identical.diverged, false);
  const diverged = scrubber.runBisect(29);
  assert.equal(diverged.diverged, true);
  assert.equal(diverged.divergent_tick, 29);
  assert.ok(diverged.probes <= diverged.max_probes);
  assert.ok(diverged.diffs.some((d) => d.system === 'transform' && d.field.includes('x_bits')));

  // Opt-in Pillar 5 Micro-Approval Card state machine (no client-side hardcoded action allowlist).
  assert.throws(() => session.approvals.stage('../escape', 'bad', [], '{}'));
  const card = session.approvals.stage('config_write', 'Write engine.toml', ['+ max_jobs = 8'], '{"max_jobs":8}');
  assert.equal(card.status, 'pending');
  assert.equal(card.danger, true);
  assert.throws(() => session.approvals.consume(card.approval_id, 'config_write'));
  session.approvals.approve(card.approval_id);
  assert.throws(() => session.approvals.consume(card.approval_id, 'baseline_update'));
  const consumed = session.approvals.consume(card.approval_id, 'config_write');
  assert.equal(consumed.status, 'consumed');
  assert.throws(() => session.approvals.consume(card.approval_id, 'config_write'));
});

test('tier1 (CTRL-06): editor UI invokes actions directly by default and opens approval modal only on APPROVAL_REQUIRED', async () => {
  const session = core.createEditorSession();
  let modalCalls = 0;
  const rpcHistory = [];

  // Default-open allow: executes directly without opening approval modal.
  const direct = await core.invokeEngineActionWithApproval(
    'config_write',
    { max_jobs: 8 },
    {
      approvals: session.approvals,
      rpcCall: async (endpoint, body) => {
        rpcHistory.push({ endpoint, body });
        return { ok: true };
      },
      confirmApproval: async () => {
        modalCalls += 1;
        return true;
      },
    }
  );
  assert.equal(direct.status, 'executed');
  assert.equal(modalCalls, 0);
  assert.equal(session.approvals.cards().length, 0);
  assert.equal(rpcHistory.length, 1);
  assert.equal(rpcHistory[0].endpoint, '/api/svc/engine/owo_engine_config_write');

  // Opt-in prompt-user: daemon returns APPROVAL_REQUIRED -> opens modal -> calls approval.confirm then command.invoke with approval_token.
  const promptCalls = [];
  const prompted = await core.invokeEngineActionWithApproval(
    'baseline_update',
    { target: 'sxs_01' },
    {
      approvals: session.approvals,
      rpcCall: async (endpoint, body) => {
        promptCalls.push({ endpoint, body });
        if (promptCalls.length === 1) {
          const err = new Error('APPROVAL_REQUIRED');
          err.code = 'APPROVAL_REQUIRED';
          err.approval_id = 'apr_daemon_0001';
          throw err;
        }
        if (endpoint === '/api/svc/engine/approval.confirm') {
          assert.deepEqual(body, { approval_id: 'apr_daemon_0001' });
          return { approval_id: 'apr_daemon_0001', confirmed: true };
        }
        assert.equal(endpoint, '/api/svc/engine/command.invoke');
        assert.equal(body.command, 'engine.baseline_update');
        assert.deepEqual(body.arguments, { target: 'sxs_01' });
        assert.equal(body.approval_token, 'apr_daemon_0001');
        return { updated: true };
      },
      confirmApproval: async () => {
        modalCalls += 1;
        return true;
      },
    }
  );
  assert.equal(prompted.status, 'approved');
  assert.equal(modalCalls, 1);
  assert.equal(promptCalls.length, 3);
  assert.equal(promptCalls[1].endpoint, '/api/svc/engine/approval.confirm');
  assert.equal(promptCalls[2].endpoint, '/api/svc/engine/command.invoke');
  assert.equal(prompted.card.approval_id, 'apr_daemon_0001');
  assert.equal(session.approvals.get('apr_daemon_0001').status, 'consumed');

  // Opt-in prompt-user denied: calls approval.deny with { approval_id }.
  const denyCalls = [];
  const denied = await core.invokeEngineActionWithApproval(
    'config_write',
    { toml: 'schema_version = 1\n' },
    {
      approvals: session.approvals,
      rpcCall: async (endpoint, body) => {
        denyCalls.push({ endpoint, body });
        if (denyCalls.length === 1) {
          const err = new Error('APPROVAL_REQUIRED');
          err.code = 'APPROVAL_REQUIRED';
          err.approval_id = 'apr_daemon_0002';
          throw err;
        }
        assert.equal(endpoint, '/api/svc/engine/approval.deny');
        assert.deepEqual(body, { approval_id: 'apr_daemon_0002' });
        return { approval_id: 'apr_daemon_0002', denied: true };
      },
      confirmApproval: async () => false,
    }
  );
  assert.equal(denied.status, 'denied');
  assert.equal(denyCalls.length, 2);
  assert.equal(denyCalls[1].endpoint, '/api/svc/engine/approval.deny');
  assert.equal(session.approvals.get('apr_daemon_0002').status, 'denied');

  // Opt-in deny: POLICY_DENIED propagates without opening modal.
  await assert.rejects(
    () =>
      core.invokeEngineActionWithApproval(
        'build_publish_wasm',
        {},
        {
          approvals: session.approvals,
          rpcCall: async () => {
            const err = new Error('POLICY_DENIED');
            err.code = 'POLICY_DENIED';
            throw err;
          },
          confirmApproval: async () => {
            modalCalls += 1;
            return true;
          },
        }
      ),
    /POLICY_DENIED/
  );
  assert.equal(modalCalls, 1);
});

test('tier2 (EDIT-03): Live Agent Mirror edits, play_* ticks, Cmd+Z undo, and seamless takeover', async () => {
  const session = core.createEditorSession();
  const origX = session.selectedEntity().transform.position.x_bits;

  // Agent edits scene -> live-mirrored with selection & camera highlight.
  session.applyAgentEdit('agent_builder', {
    op: 'set_transform',
    id: 'hero_sxs',
    transform: {
      yaw_bam: 0x40000000,
      position: { x_bits: 3 * 65536, y_bits: 0, z_bits: 5 * 65536 },
      scale: { x_bits: 65536, y_bits: 65536, z_bits: 65536 },
    },
  });
  assert.equal(session.state.mirror.agentSelectedEntityId, 'hero_sxs');
  assert.equal(session.state.mirror.agentCamera.position_bits[0], 3 * 65536);
  assert.equal(session.selectedEntity().transform.position.x_bits, 3 * 65536);

  // Human Cmd+Z reverts agent edit cleanly and refreshes agent_camera.
  assert.equal(await session.undo(), true);
  assert.equal(session.selectedEntity().transform.position.x_bits, origX);
  assert.equal(session.state.mirror.agentCamera.position_bits[0], origX);

  // Agent drives via play_* -> instant human takeover hands off InputSnapshot seamlessly.
  session.releaseToAgent('agent_driver');
  const agentInput = { buttons: 2, move_x: 12000, move_z: 32767 };
  session.applyAgentPlayTick('agent_driver', 10, agentInput, 'a'.repeat(64), {
    entity_id: 'hero_sxs',
    position_bits: [65536, 0, 131072],
    yaw_bam: 0x20000000,
  });
  assert.equal(session.state.mirror.playTick, 10);

  const receipt = session.humanTakeover(null);
  assert.equal(session.state.mirror.owner.owner, 'human');
  assert.deepEqual(receipt.handed_off_input, agentInput);
  assert.equal(receipt.tick, 10);

  // Agent play tick after takeover fails closed.
  assert.throws(() => session.applyAgentPlayTick('agent_driver', 11, agentInput, 'b'.repeat(64)));

  // Human continues seamlessly.
  session.humanAct(11, { buttons: 1, move_x: -4000, move_z: 16000 }, 'c'.repeat(64));
  assert.equal(session.state.mirror.playTick, 11);
  assert.ok(session.state.mirror.activityFeed.some((e) => e.kind === 'human_takeover'));
});

test('tier3 (EDIT-03): PIE stop restores exact pre-play hash in <1 ms and Edit-and-Re-sim matches headless parity', () => {
  const session = core.createEditorSession();
  const preHash = core.computeSceneHashHex(session.state.scene);

  session.pie.startPlay();
  for (let i = 0; i < 120; i += 1) {
    session.pie.stepForward({ move_x: 4096, move_z: 8192, buttons: i & 1 });
  }
  const t0 = process.hrtime.bigint();
  const rep = session.pie.stopAndRestore();
  const elapsedUs = Number(process.hrtime.bigint() - t0) / 1000;
  assert.equal(rep.exact_match, true);
  assert.equal(rep.restored_hash, preHash);
  assert.ok(elapsedUs < 1000, `PIE stopAndRestore took ${elapsedUs} us (budget < 1000 us)`);

  const timeline = [];
  for (let i = 0; i < 120; i += 1) {
    timeline.push({ move_x: ((i % 3) - 1) * 4096, move_z: 8192, buttons: 0 });
  }
  const scrubber = core.createReplayScrubber(session.state.scene, timeline, { snapshotCapacity: 32 });
  const resim = scrubber.editInputAndResimulate(30, { move_x: 32768, move_z: -16384, buttons: 3 });
  const parity = scrubber.verifyHeadlessParity();
  assert.equal(parity.matches, true);
  assert.equal(parity.final_state_hash, resim.final_state_hash);
  assert.equal(parity.final_chain_hash, resim.final_chain_hash);
  // Cursor parity also holds when seeked mid-timeline.
  scrubber.seek(15);
  assert.equal(scrubber.verifyHeadlessParity().matches, true);
});

test('tier4 (EDIT-03): fuzz concurrent takeover, Cmd+Z undo, scrubber scrubbing, and live MCP mutations', async () => {
  let seed = 0x36ed1703;
  const nextRand = () => {
    seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0;
    return seed;
  };

  const session = core.createEditorSession();
  const timeline = [];
  for (let i = 0; i < 48; i += 1) {
    timeline.push({ move_x: 4096, move_z: 4096, buttons: 0 });
  }
  const scrubber = core.createReplayScrubber(session.state.scene, timeline, { snapshotCapacity: 16 });

  let prevSeq = 0;
  let playTick = 0;

  for (let step = 0; step < 600; step += 1) {
    const r = nextRand();
    const op = r % 5;
    if (op === 0) {
      session.applyAgentEdit('agent_fuzz', {
        op: 'set_transform',
        id: 'hero_sxs',
        transform: {
          yaw_bam: (r << 8) >>> 0,
          position: { x_bits: ((r & 0xff) - 128) * 16384, y_bits: 0, z_bits: 0 },
          scale: { x_bits: 65536, y_bits: 65536, z_bits: 65536 },
        },
      });
    } else if (op === 1) {
      await session.undo();
    } else if (op === 2) {
      const rec = session.humanTakeover(null);
      assert.equal(session.state.mirror.owner.owner, 'human');
      assert.ok(rec.seq > prevSeq);
    } else if (op === 3) {
      if ((r & 8) !== 0) session.releaseToAgent('agent_fuzz');
      playTick += 1;
      const inp = { buttons: r & 3, move_x: ((r >> 8) & 0x3fff) - 8192, move_z: 4096 };
      if (session.state.mirror.owner.owner === 'human') {
        assert.throws(() => session.applyAgentPlayTick('agent_fuzz', playTick, inp, 'd'.repeat(64)));
      } else {
        const cam = (r & 16) !== 0
          ? { entity_id: (r & 32) !== 0 ? 'nonexistent_entity' : 'hero_sxs', position_bits: [0, 0, 0], yaw_bam: 0 }
          : null;
        session.applyAgentPlayTick('agent_fuzz', playTick, inp, 'd'.repeat(64), cam);
        assert.equal(session.state.mirror.playTick, playTick);
      }
    } else {
      const target = r % (scrubber.state.totalTicks + 1);
      const seek = scrubber.seek(target);
      assert.equal(seek.tick, target);
      if (step % 30 === 0) {
        const res = scrubber.editInputAndResimulate(r % scrubber.state.totalTicks, {
          move_x: 8192,
          move_z: -4096,
          buttons: 1,
        });
        assert.equal(scrubber.verifyHeadlessParity().final_chain_hash, res.final_chain_hash);
      }
    }

    assert.ok(session.state.mirror.commandSeq >= prevSeq);
    prevSeq = session.state.mirror.commandSeq;
    assert.ok(session.state.mirror.activityFeed.length <= 256);
    if (session.state.mirror.agentSelectedEntityId) {
      assert.ok(
        session.state.scene.entities.some((e) => e.id === session.state.mirror.agentSelectedEntityId)
      );
    }
  }
});

// ---------------------------------------------------------------------------
// UI-STD (#95): Unit & Static Contract Checks
// ---------------------------------------------------------------------------

test('tier1: editor-ui helpers deterministic inspector ids, LUT clamping, disabled states, color-scheme', () => {
  const idA = uiHelpers.buildInspectorFieldId('hero_sxs', 'components.mesh.palette_index');
  const idB = uiHelpers.buildInspectorFieldId('hero_sxs', 'components.mesh.palette_index');
  assert.equal(idA, idB);
  assert.match(idA, /^inspector-[a-zA-Z0-9_-]+$/);
  assert.notEqual(
    uiHelpers.buildInspectorFieldId('hero_sxs', 'transform.position.x_bits'),
    uiHelpers.buildInspectorFieldId('hero_sxs', 'transform.position.z_bits')
  );

  // LUT keyboard clamping 0..255 on +/-1 and +/-16
  assert.equal(uiHelpers.stepPaletteIndex(0, 'ArrowLeft'), 0);
  assert.equal(uiHelpers.stepPaletteIndex(0, 'ArrowUp'), 0);
  assert.equal(uiHelpers.stepPaletteIndex(0, 'ArrowRight'), 1);
  assert.equal(uiHelpers.stepPaletteIndex(0, 'ArrowDown'), 16);
  assert.equal(uiHelpers.stepPaletteIndex(255, 'ArrowRight'), 255);
  assert.equal(uiHelpers.stepPaletteIndex(255, 'ArrowDown'), 255);
  assert.equal(uiHelpers.stepPaletteIndex(255, 'ArrowLeft'), 254);
  assert.equal(uiHelpers.stepPaletteIndex(255, 'ArrowUp'), 239);
  assert.equal(uiHelpers.stepPaletteIndex(24, 'Enter'), null);

  // Disabled-state syncing for undo/redo and PIE controls
  assert.deepEqual(
    uiHelpers.computeControlDisabledStates({ undoStack: [], redoStack: [] }, { mode: 'stopped', tick: 0 }),
    { undo: true, redo: true, piePause: true, pieStop: true, pieStepBack: true }
  );
  assert.deepEqual(
    uiHelpers.computeControlDisabledStates({ undoStack: ['a'], redoStack: ['b'] }, { mode: 'playing', tick: 5 }),
    { undo: false, redo: false, piePause: false, pieStop: false, pieStepBack: false }
  );
  assert.deepEqual(
    uiHelpers.computeControlDisabledStates({ undoStack: [], redoStack: [] }, { mode: 'paused', tick: 0 }),
    { undo: true, redo: true, piePause: true, pieStop: false, pieStepBack: true }
  );

  // Color-scheme mapping across light/dark presets
  assert.equal(uiHelpers.resolveColorScheme('owo_brass'), 'dark');
  assert.equal(uiHelpers.resolveColorScheme('monochrome_dark'), 'dark');
  assert.equal(uiHelpers.resolveColorScheme('slate_light'), 'light');
  assert.equal(uiHelpers.resolveColorScheme('monochrome_light'), 'light');
});

test('tier1: UI-STD static hygiene for editor UI and WASM boot shell', () => {
  const editorHtml = fs.readFileSync(path.join(UI_DIR, 'index.html'), 'utf8');
  const editorCss = fs.readFileSync(path.join(UI_DIR, 'editor.css'), 'utf8');
  const webDir = path.join(REPO_ROOT, 'crates/owo-engine-web/web');
  const webHtml = fs.readFileSync(path.join(webDir, 'index.html'), 'utf8');
  const webCss = fs.readFileSync(path.join(webDir, 'shell.css'), 'utf8');
  const webBoot = fs.readFileSync(path.join(webDir, 'boot.js'), 'utf8');

  // Zero inline <script> or inline style= in editor or WASM shell
  assert.doesNotMatch(editorHtml, /\sstyle\s*=/i, 'editor index.html must have zero inline style=');
  assert.doesNotMatch(webHtml, /<script(?![^>]*\bsrc=)[^>]*>/i, 'WASM index.html must have zero inline <script>');
  assert.doesNotMatch(webHtml, /\sstyle\s*=/i, 'WASM index.html must have zero inline style=');
  assert.doesNotMatch(webHtml, /<style\b/i, 'WASM index.html must have zero inline <style>');
  assert.match(webHtml, /<meta\s+name="color-scheme"\s+content="dark"/i);
  assert.match(webHtml, /id="owo-canvas"[^>]*aria-label="OwO Engine Viewport"/);
  assert.match(webCss, /background:\s*var\(--bg-window,\s*var\(--owo-bg-window,\s*#101113\)\)/i);
  assert.match(webBoot, /import\s*\{\s*bootOwoEngine\s*\}\s*from\s*["']\.\/loader\.js["']/);

  // Canonical product badge & zero UI-kit collisions
  assert.doesNotMatch(editorHtml, /owo-brand-mark/, 'legacy .owo-brand-mark must be removed');
  assert.doesNotMatch(editorCss, /\.owo-brand-mark\b/, 'legacy .owo-brand-mark CSS must be removed');
  assert.doesNotMatch(editorCss, /\.owo-approval-actions\b/, '.owo-approval-actions must not collide with owo-ui.css');
  assert.doesNotMatch(editorCss, /\.owo-pill-ok\b/, 'legacy .owo-pill-ok must be removed');
  assert.match(editorHtml, /class="owo-product-badge"/);
  assert.match(editorHtml, /src="\.\/assets\/product-icons\/svg\/owo-engine\.svg"/);
  assert.match(editorHtml, /class="owo-gate-triggers"/);

  // UI-OVERHAUL (#113): embedded chrome contract, single 32px 4-tab bar, no Hierarchy/Inspector/double tabs
  assert.match(editorHtml, /<header\s+class="owo-topbar"/);
  assert.match(editorCss, /html\[data-owo-embedded="true"\]\s+\.owo-topbar\s*\{[^}]*display:\s*none/);
  assert.match(editorCss, /\.owo-subnav\s*\{[^}]*height:\s*32px/);
  assert.match(editorHtml, /role="tablist"/);
  assert.equal((editorHtml.match(/role="tablist"/g) || []).length, 1, 'exactly one tablist (no double tab bar)');
  for (const label of ['3D Viewport', 'Scripts', 'Shaders', 'WASM']) {
    assert.ok(editorHtml.includes(label), `editor index.html missing tab label: ${label}`);
    assert.ok(webHtml.includes(label), `web index.html missing tab label: ${label}`);
  }
  for (const forbidden of [
    'owo-panel-hierarchy',
    'hierarchy-list',
    'owo-panel-inspector',
    'inspector-fields',
    'owo-tab-row',
    'data-browser-tab',
    'id="theme-select"',
  ]) {
    assert.ok(!editorHtml.includes(forbidden), `editor index.html must not contain legacy ${forbidden}`);
  }

  assert.match(webHtml, /<header\s+class="owo-topbar"/);
  assert.match(webCss, /html\[data-owo-embedded="true"\]\s+\.owo-topbar\s*\{[^}]*display:\s*none/);
  assert.match(webCss, /\.owo-subnav\s*\{[^}]*height:\s*32px/);
  assert.equal((webHtml.match(/role="tablist"/g) || []).length, 1, 'web shell must have exactly one tablist');
  assert.ok(!webHtml.includes('owo-panel-hierarchy'), 'web shell must not contain Hierarchy pane');
  assert.ok(!webHtml.includes('owo-panel-inspector'), 'web shell must not contain Inspector pane');

  // Active button hover contrast >= 4.5:1 across all 9 themes in themes.css
  const themesCss = fs.readFileSync(path.join(REPO_ROOT, '.owo-spec/themes/themes.css'), 'utf8');
  const themesJson = JSON.parse(
    fs.readFileSync(path.join(REPO_ROOT, '.owo-spec/themes/themes.json'), 'utf8')
  );
  for (const preset of themesJson.presets) {
    const blockMatch = themesCss.match(
      new RegExp(`\\[data-owo-theme="${preset.id}"\\][^{]*\\{([^}]+)\\}`)
    );
    assert.ok(blockMatch, `missing CSS block for theme ${preset.id}`);
    const block = blockMatch[1];
    const inkMatch = block.match(/--owo-accent-ink:\s*(#[0-9a-fA-F]{6})/);
    const primaryMatch = block.match(/--owo-accent-primary:\s*(#[0-9a-fA-F]{6})/);
    const hoverMatch = block.match(/--owo-accent-primary-hover:\s*(#[0-9a-fA-F]{6})/);
    assert.ok(inkMatch && primaryMatch && hoverMatch, `missing accent tokens in theme ${preset.id}`);
    const activeRatio = contrastRatio(inkMatch[1], primaryMatch[1]);
    const hoverRatio = contrastRatio(inkMatch[1], hoverMatch[1]);
    assert.ok(
      activeRatio >= 4.5,
      `theme ${preset.id} active button contrast ${activeRatio.toFixed(2)} < 4.5`
    );
    assert.ok(
      hoverRatio >= 4.5,
      `theme ${preset.id} active:hover button contrast ${hoverRatio.toFixed(2)} < 4.5`
    );
  }
});
