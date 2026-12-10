/* OwO Engine Embedded & Standalone UI Controller (Figma Page 11 · Wave 3 UI Overhaul)
 * Strict-CSP compliant: pure DOM textContent + 2D canvas palette, zero dynamic code execution or inline styles. */

(function initOwOEngineEditorUI(root) {
  'use strict';

  const LIGHT_THEMES = new Set(['slate_light', 'monochrome_light']);
  const ENGINE_TABS = Object.freeze(['viewport', 'scripts', 'shaders', 'wasm']);

  const DEFAULT_SCRIPTS = Object.freeze([
    {
      id: 'hero_sxs.rhai',
      badge: 'RUN',
      badgeKind: 'ok',
      source: [
        '// hero_sxs.rhai — deterministic fixed-point vehicle script (no_float)',
        'fn on_init(q, cmds) {',
        '  cmds.set_hud_slot(0, 1);',
        '}',
        '',
        'fn on_tick(q, cmds) {',
        '  let speed_mm = q.player_speed_mm();',
        '  cmds.set_hud_slot(1, speed_mm);',
        '}',
      ].join('\n'),
    },
    {
      id: 'orbit_cam.rhai',
      badge: 'RUN',
      badgeKind: 'ok',
      source: [
        '// orbit_cam.rhai — integer BAM camera rig (0..2^32)',
        'fn on_tick(q, cmds) {',
        '  let yaw_bam = (q.tick() * 11930464) & 0x7fffffff;',
        '  cmds.set_camera_yaw_bam(yaw_bam);',
        '}',
      ].join('\n'),
    },
    {
      id: 'ps1_dither.wgsl',
      badge: 'GPU',
      badgeKind: 'info',
      source: [
        '// ps1_dither.wgsl — 160x120 integer vertex snap + 15-bit Bayer 4x4 dither',
        '@vertex fn vs_main(@location(0) pos: vec3<f32>) -> @builtin(position) vec4<f32> {',
        '  let clip = uniforms.mvp * vec4<f32>(pos, 1.0);',
        '  let snap = vec2<f32>(160.0, 120.0);',
        '  return vec4<f32>(floor(clip.xy / clip.w * snap) / snap * clip.w, clip.z, clip.w);',
        '}',
      ].join('\n'),
    },
  ]);

  function buildInspectorFieldId(entityId, fieldPath) {
    const cleanEntity = String(entityId || 'entity').replace(/[^a-zA-Z0-9_-]+/g, '_');
    const cleanPath = String(fieldPath || 'field').replace(/[^a-zA-Z0-9_-]+/g, '_');
    return `inspector-${cleanEntity}-${cleanPath}`;
  }

  function stepPaletteIndex(currentIndex, key) {
    const base = Number.isFinite(currentIndex) ? Math.trunc(currentIndex) : 0;
    let delta = null;
    if (key === 'ArrowLeft') delta = -1;
    else if (key === 'ArrowRight') delta = 1;
    else if (key === 'ArrowUp') delta = -16;
    else if (key === 'ArrowDown') delta = 16;
    if (delta === null) return null;
    return Math.min(255, Math.max(0, base + delta));
  }

  function computeControlDisabledStates(sessionState, pieState) {
    const undoLen = Array.isArray(sessionState?.undoStack) ? sessionState.undoStack.length : 0;
    const redoLen = Array.isArray(sessionState?.redoStack) ? sessionState.redoStack.length : 0;
    const mode = pieState && typeof pieState.mode === 'string' ? pieState.mode : 'stopped';
    const tick = pieState && typeof pieState.tick === 'number' ? pieState.tick : 0;
    return {
      undo: undoLen === 0,
      redo: redoLen === 0,
      piePause: mode !== 'playing',
      pieStop: mode === 'stopped',
      pieStepBack: mode === 'stopped' || tick <= 0,
    };
  }

  function resolveColorScheme(themeId) {
    return LIGHT_THEMES.has(String(themeId || '')) ? 'light' : 'dark';
  }

  function resolveActiveTab(rawTab) {
    const candidate = String(rawTab || '').toLowerCase();
    return ENGINE_TABS.includes(candidate) ? candidate : 'viewport';
  }

  const helpers = Object.freeze({
    ENGINE_TABS,
    buildInspectorFieldId,
    stepPaletteIndex,
    computeControlDisabledStates,
    resolveColorScheme,
    resolveActiveTab,
  });

  if (root && typeof root === 'object') {
    root.OwOEngineEditorUIHelpers = helpers;
  }
  if (typeof module !== 'undefined' && module.exports) {
    module.exports = helpers;
  }

  function syncEmbeddedAndTheme(owoUI) {
    const docEl = document.documentElement;
    const params =
      typeof location !== 'undefined' && typeof location.search === 'string'
        ? new URLSearchParams(location.search)
        : null;

    if (owoUI && typeof owoUI.syncEmbeddedMode === 'function') {
      owoUI.syncEmbeddedMode();
    } else if (docEl) {
      const flag = params ? params.get('embedded') : null;
      const isOwoUi = typeof location !== 'undefined' && location.protocol === 'owo-ui:';
      if (docEl.getAttribute('data-owo-embedded') === 'true' || flag === '1' || flag === 'true' || isOwoUi) {
        docEl.setAttribute('data-owo-embedded', 'true');
      }
    }

    const requestedTheme =
      (params && params.get('theme')) ||
      (docEl && docEl.getAttribute('data-owo-theme')) ||
      'owo_brass';
    const applied =
      owoUI && typeof owoUI.applyTheme === 'function'
        ? owoUI.applyTheme(requestedTheme)
        : requestedTheme;
    if (docEl) {
      docEl.setAttribute('data-owo-theme', applied);
    }
    const meta = document.querySelector('meta[name="color-scheme"]');
    if (meta) {
      meta.setAttribute('content', resolveColorScheme(applied));
    }
    return { appliedTheme: applied, initialTab: resolveActiveTab(params ? params.get('tab') : 'viewport') };
  }

  function bootEditorUI() {
    const core = root.OwOEngineEditorCore;
    const owoUI = root.OwOUI;
    if (!core || typeof document === 'undefined') return;

    const rpcCall =
      owoUI && typeof owoUI.transport === 'function' && owoUI.transport() !== 'offline'
        ? owoUI.call
        : null;

    const session = core.createEditorSession({ rpcCall });
    const bootMeta = syncEmbeddedAndTheme(owoUI);
    session.state.theme = bootMeta.appliedTheme;

    const el = {
      parityBadge: document.getElementById('parity-status-badge'),
      subnavPill: document.getElementById('subnav-status-pill'),
      stageSlot: document.getElementById('metal-stage-slot'),
      stageRectReadout: document.getElementById('stage-rect-readout'),
      pickReadout: document.getElementById('pick-hit-readout'),
      hudTick: document.getElementById('hud-tick'),
      hudEntities: document.getElementById('hud-entities'),
      hudPacing: document.getElementById('hud-frame-pacing'),
      hudDrops: document.getElementById('hud-over-budget'),
      hudHash: document.getElementById('hud-state-hash'),
      pieStatusChip: document.getElementById('pie-status-chip'),
      scrubberRange: document.getElementById('replay-scrubber-range'),
      scrubberTickReadout: document.getElementById('scrubber-tick-readout'),
      scrubberParityChip: document.getElementById('scrubber-parity-chip'),
      btnPiePlay: document.getElementById('btn-pie-play'),
      btnPiePause: document.getElementById('btn-pie-pause'),
      btnPieStepBack: document.getElementById('btn-pie-step-back'),
      btnPieStepFwd: document.getElementById('btn-pie-step-fwd'),
      btnPieStop: document.getElementById('btn-pie-stop'),
      scriptsList: document.getElementById('scripts-list'),
      scriptActiveName: document.getElementById('script-active-name'),
      scriptActiveBadge: document.getElementById('script-active-badge'),
      scriptSourceView: document.getElementById('script-source-view'),
      palettePresetSelect: document.getElementById('palette-preset-select'),
      paletteCanvas: document.getElementById('palette-lut-canvas'),
      paletteReadout: document.getElementById('palette-selected-readout'),
      shaderSourceView: document.getElementById('shader-source-view'),
      approvalModalHost: document.getElementById('approval-modal-host'),
      approvalHost: document.getElementById('approval-card-host'),
    };

    const defaultTimeline = [];
    for (let i = 0; i < 64; i += 1) {
      defaultTimeline.push({
        move_x: ((i % 4) - 1) * 4096,
        move_z: 8192,
        buttons: i % 5 === 0 ? 1 : 0,
      });
    }
    const scrubber = core.createReplayScrubber(session.state.scene, defaultTimeline);
    let cachedParity = scrubber.verifyHeadlessParity();
    let activeTab = bootMeta.initialTab;
    let selectedScriptId = DEFAULT_SCRIPTS[0].id;
    let activeModalApprovalId = null;

    function notify(msg, kind) {
      if (owoUI && typeof owoUI.toast === 'function') {
        const mapped = kind === 'error' || kind === 'warn' ? kind : 'ok';
        owoUI.toast(msg, mapped);
      }
    }

    function clearNode(node) {
      while (node && node.firstChild) {
        node.removeChild(node.firstChild);
      }
    }

    function syncControlDisabledStates() {
      const states = computeControlDisabledStates(session.state, session.pie.state);
      if (el.btnPiePause) el.btnPiePause.disabled = states.piePause;
      if (el.btnPieStop) el.btnPieStop.disabled = states.pieStop;
      if (el.btnPieStepBack) el.btnPieStepBack.disabled = states.pieStepBack;
    }

    function updateSubnavPill() {
      if (!el.subnavPill) return;
      if (activeTab === 'viewport') {
        el.subnavPill.textContent = `60.0 FPS · SEED 0x4F774F`;
      } else if (activeTab === 'scripts') {
        const activeCount = DEFAULT_SCRIPTS.filter((s) => s.badge === 'RUN').length;
        el.subnavPill.textContent = `${activeCount} Active Scripts`;
      } else if (activeTab === 'shaders') {
        el.subnavPill.textContent = `WGSL · 15-BIT · LUT #${session.state.selectedPaletteIndex}`;
      } else {
        el.subnavPill.textContent = 'WASM · WebGPU / WebGL2';
      }
    }

    function setActiveTab(tabId) {
      activeTab = resolveActiveTab(tabId);
      for (const tabBtn of document.querySelectorAll('[data-engine-tab]')) {
        const isCurrent = tabBtn.getAttribute('data-engine-tab') === activeTab;
        tabBtn.classList.toggle('is-active', isCurrent);
        tabBtn.setAttribute('aria-selected', String(isCurrent));
        tabBtn.setAttribute('tabindex', isCurrent ? '0' : '-1');
      }
      for (const panel of document.querySelectorAll('[data-engine-panel]')) {
        const isCurrent = panel.getAttribute('data-engine-panel') === activeTab;
        panel.classList.toggle('is-active', isCurrent);
        panel.classList.toggle('is-hidden', !isCurrent);
        panel.hidden = !isCurrent;
      }
      updateSubnavPill();
      if (activeTab === 'shaders') {
        renderPaletteCanvas();
      }
    }

    function renderScripts() {
      if (!el.scriptsList) return;
      clearNode(el.scriptsList);
      const selected = DEFAULT_SCRIPTS.find((s) => s.id === selectedScriptId) || DEFAULT_SCRIPTS[0];
      selectedScriptId = selected.id;

      for (const item of DEFAULT_SCRIPTS) {
        const li = document.createElement('li');
        li.className = item.id === selectedScriptId ? 'owo-script-item is-selected' : 'owo-script-item';
        li.setAttribute('role', 'option');
        li.setAttribute('tabindex', '0');
        li.setAttribute('aria-selected', String(item.id === selectedScriptId));

        const name = document.createElement('span');
        name.textContent = item.id;

        const badge = document.createElement('span');
        badge.className = `owo-status-badge owo-status-badge--${item.badgeKind}`;
        badge.textContent = item.badge;

        li.appendChild(name);
        li.appendChild(badge);
        li.addEventListener('click', () => {
          selectedScriptId = item.id;
          renderScripts();
        });
        li.addEventListener('keydown', (evt) => {
          if (evt.key === 'Enter' || evt.key === ' ') {
            evt.preventDefault();
            selectedScriptId = item.id;
            renderScripts();
          }
        });
        el.scriptsList.appendChild(li);
      }

      if (el.scriptActiveName) el.scriptActiveName.textContent = selected.id;
      if (el.scriptActiveBadge) {
        el.scriptActiveBadge.className = `owo-status-badge owo-status-badge--${selected.badgeKind}`;
        el.scriptActiveBadge.textContent = selected.badge;
      }
      if (el.scriptSourceView) el.scriptSourceView.textContent = selected.source;
      if (el.shaderSourceView) el.shaderSourceView.textContent = DEFAULT_SCRIPTS[2].source;
    }

    function renderPaletteCanvas() {
      if (!el.paletteCanvas) return;
      const ctx = el.paletteCanvas.getContext('2d');
      if (!ctx) return;
      const palette = core.generatePalette256(session.state.palettePreset);
      const cell = 16;
      for (let idx = 0; idx < 256; idx += 1) {
        const entry = palette.entries[idx];
        const x = (idx % 16) * cell;
        const y = Math.floor(idx / 16) * cell;
        ctx.fillStyle = `rgb(${entry.r}, ${entry.g}, ${entry.b})`;
        ctx.fillRect(x, y, cell, cell);
        if (idx === session.state.selectedPaletteIndex) {
          ctx.strokeStyle = 'rgb(255, 255, 255)';
          ctx.lineWidth = 2;
          ctx.strokeRect(x + 1, y + 1, cell - 2, cell - 2);
        }
      }
      if (el.paletteReadout) {
        el.paletteReadout.textContent = `Idx ${session.state.selectedPaletteIndex}`;
      }
      updateSubnavPill();
    }

    function renderHudAndStage() {
      session.syncHudSlots(7420);
      const hud = session.state.hud;
      const rect = session.state.stageRect;
      if (el.parityBadge) {
        el.parityBadge.textContent = `Rev ${session.state.revision} · Parity Synced`;
      }
      if (el.stageRectReadout) {
        el.stageRectReadout.textContent = `Stage ${rect.width_px}x${rect.height_px} @ ${(rect.backing_scale_milli / 1000).toFixed(1)}x`;
      }
      if (el.pickReadout) {
        el.pickReadout.textContent = session.state.selectedEntityId
          ? `Pick: ${session.state.selectedEntityId}`
          : 'Pick: none';
      }
      if (el.hudTick) el.hudTick.textContent = `Tick ${hud[1]}`;
      if (el.hudEntities) el.hudEntities.textContent = `Entities ${hud[4]}/${hud[3]}`;
      if (el.hudPacing) el.hudPacing.textContent = `Frame ${hud[9]} / ${hud[10]} us (120 Hz)`;
      if (el.hudDrops) el.hudDrops.textContent = `Drops ${hud[11]}`;
      if (el.hudHash) {
        el.hudHash.textContent = `sha256:${(hud[16] >>> 0).toString(16).padStart(8, '0')}`;
      }
    }

    function renderPieAndScrubber() {
      const pie = session.pie.state;
      if (el.pieStatusChip) {
        el.pieStatusChip.textContent = `PIE: ${pie.mode} · tick ${pie.tick}`;
      }
      if (el.scrubberRange) {
        el.scrubberRange.max = String(scrubber.state.totalTicks);
        el.scrubberRange.value = String(scrubber.state.cursorTick);
      }
      if (el.scrubberTickReadout) {
        el.scrubberTickReadout.textContent = `Frame ${scrubber.state.cursorTick} / ${scrubber.state.totalTicks}`;
      }
      if (el.scrubberParityChip) {
        el.scrubberParityChip.textContent = cachedParity.matches
          ? '0 drift · parity ok'
          : 'drift detected';
      }
      syncControlDisabledStates();
    }

    function renderApprovals() {
      if (!el.approvalHost) return;
      clearNode(el.approvalHost);
      const cards = session.approvals
        .cards()
        .filter((card) => !(activeModalApprovalId && card.approval_id === activeModalApprovalId));
      for (const card of cards) {
        const box = document.createElement('div');
        box.className = card.danger ? 'owo-approval-card is-danger' : 'owo-approval-card';

        const title = document.createElement('strong');
        title.textContent = `${card.summary} [${card.status}]`;
        box.appendChild(title);

        if (card.status === 'pending') {
          const actions = document.createElement('div');
          actions.className = 'owo-approval-card-actions';

          const approveBtn = document.createElement('button');
          approveBtn.type = 'button';
          approveBtn.className = 'owo-btn owo-btn-sm';
          approveBtn.textContent = 'Approve';
          approveBtn.addEventListener('click', () => {
            session.approvals.approve(card.approval_id);
            notify(`Approved ${card.action}`, 'ok');
            renderApprovals();
          });

          const denyBtn = document.createElement('button');
          denyBtn.type = 'button';
          denyBtn.className = 'owo-btn owo-btn-sm';
          denyBtn.textContent = 'Deny';
          denyBtn.addEventListener('click', () => {
            session.approvals.deny(card.approval_id);
            notify(`Denied ${card.action}`, 'warn');
            renderApprovals();
          });

          actions.appendChild(approveBtn);
          actions.appendChild(denyBtn);
          box.appendChild(actions);
        }
        el.approvalHost.appendChild(box);
      }
    }

    function renderAll() {
      renderHudAndStage();
      renderPieAndScrubber();
      renderApprovals();
      updateSubnavPill();
    }

    function performRaycastPick(originXInt) {
      const hit = core.raycastPickScene(session.state.scene, {
        origin: { x_bits: originXInt * 65536, y_bits: 0, z_bits: -12 * 65536 },
        direction: { x_bits: 0, y_bits: 0, z_bits: 65536 },
      });
      session.state.selectedEntityId = hit ? hit.entity_id : null;
      renderAll();
    }

    // Tab bar click + keyboard navigation
    const tabButtons = Array.from(document.querySelectorAll('[data-engine-tab]'));
    for (const tabBtn of tabButtons) {
      tabBtn.addEventListener('click', () => {
        setActiveTab(tabBtn.getAttribute('data-engine-tab'));
      });
      tabBtn.addEventListener('keydown', (evt) => {
        const idx = tabButtons.indexOf(tabBtn);
        if (idx < 0) return;
        let nextIdx = null;
        if (evt.key === 'ArrowRight') nextIdx = (idx + 1) % tabButtons.length;
        else if (evt.key === 'ArrowLeft') nextIdx = (idx - 1 + tabButtons.length) % tabButtons.length;
        else if (evt.key === 'Home') nextIdx = 0;
        else if (evt.key === 'End') nextIdx = tabButtons.length - 1;
        if (nextIdx === null) return;
        evt.preventDefault();
        const nextBtn = tabButtons[nextIdx];
        setActiveTab(nextBtn.getAttribute('data-engine-tab'));
        nextBtn.focus();
      });
    }

    if (el.stageSlot) {
      el.stageSlot.addEventListener('click', (evt) => {
        if (evt.target && evt.target.closest && evt.target.closest('button')) return;
        const rect = el.stageSlot.getBoundingClientRect();
        const normX = rect.width > 0 ? ((evt.clientX - rect.left) / rect.width) * 2 - 1 : 0;
        performRaycastPick(Math.round(normX * 12));
      });
    }

    if (el.palettePresetSelect) {
      el.palettePresetSelect.addEventListener('change', () => {
        session.state.palettePreset = el.palettePresetSelect.value;
        renderPaletteCanvas();
      });
    }

    async function selectPaletteIndex(idx) {
      session.state.selectedPaletteIndex = idx;
      renderPaletteCanvas();
      const entity = session.selectedEntity();
      if (entity && entity.components && entity.components.mesh) {
        try {
          const cmd = core.buildInspectorCommand(entity, 'components.mesh.palette_index', idx);
          await session.dispatchCommand(cmd);
          renderAll();
        } catch (err) {
          notify(err.message, 'error');
        }
      }
    }

    if (el.paletteCanvas) {
      el.paletteCanvas.addEventListener('click', async (evt) => {
        const rect = el.paletteCanvas.getBoundingClientRect();
        if (rect.width <= 0 || rect.height <= 0) return;
        const col = Math.min(15, Math.max(0, Math.trunc(((evt.clientX - rect.left) / rect.width) * 16)));
        const row = Math.min(15, Math.max(0, Math.trunc(((evt.clientY - rect.top) / rect.height) * 16)));
        await selectPaletteIndex(row * 16 + col);
      });
      el.paletteCanvas.addEventListener('keydown', (evt) => {
        const nextIdx = stepPaletteIndex(session.state.selectedPaletteIndex, evt.key);
        if (nextIdx === null) return;
        evt.preventDefault();
        if (nextIdx === session.state.selectedPaletteIndex) return;
        void selectPaletteIndex(nextIdx);
      });
    }

    const syncBtn = document.getElementById('btn-sync-daemon');
    if (syncBtn) {
      syncBtn.addEventListener('click', async () => {
        try {
          if (rpcCall) {
            const snap = await rpcCall('/api/svc/engine/owo_engine_scene_query', {});
            session.applyConcurrentMcpSnapshot(snap);
            renderAll();
            notify(`Synced daemon revision ${session.state.revision}`, 'ok');
          } else {
            notify(`Offline parity mode (Rev ${session.state.revision})`, 'ok');
          }
        } catch (err) {
          notify(err.message, 'error');
        }
      });
    }

    for (const approvalBtn of document.querySelectorAll('[data-approval-action]')) {
      approvalBtn.addEventListener('click', async () => {
        const action = approvalBtn.getAttribute('data-approval-action');
        try {
          const outcome = await core.invokeEngineActionWithApproval(action, {}, {
            rpcCall,
            approvals: session.approvals,
            confirmApproval:
              owoUI && typeof owoUI.confirmApproval === 'function'
                ? (modalOpts) =>
                    owoUI.confirmApproval(
                      Object.assign({}, modalOpts, {
                        container: el.approvalModalHost || el.approvalHost,
                      })
                    )
                : null,
            onModalState: (modalId) => {
              activeModalApprovalId = modalId;
              renderApprovals();
            },
          });
          renderApprovals();
          if (outcome.status === 'executed') notify(`Executed ${action}`, 'ok');
          else if (outcome.status === 'approved') notify(`Approved ${action}`, 'ok');
          else if (outcome.status === 'denied') notify(`Denied ${action}`, 'warn');
          else notify(`Staged approval card for ${action}`, 'ok');
        } catch (err) {
          notify(err.message, 'error');
        }
      });
    }

    if (el.btnPiePlay) {
      el.btnPiePlay.addEventListener('click', () => {
        try {
          if (session.pie.state.mode === 'paused') session.pie.resume();
          else session.pie.startPlay();
          renderAll();
        } catch (err) {
          notify(err.message, 'error');
        }
      });
    }

    if (el.btnPiePause) {
      el.btnPiePause.addEventListener('click', () => {
        try {
          session.pie.pause();
          renderAll();
        } catch (err) {
          notify(err.message, 'error');
        }
      });
    }

    if (el.btnPieStepFwd) {
      el.btnPieStepFwd.addEventListener('click', () => {
        try {
          if (session.pie.state.mode === 'stopped') session.pie.startPlay();
          session.pie.stepForward({ move_x: 4096, move_z: 8192, buttons: 0 });
          renderAll();
        } catch (err) {
          notify(err.message, 'error');
        }
      });
    }

    if (el.btnPieStepBack) {
      el.btnPieStepBack.addEventListener('click', () => {
        try {
          session.pie.stepBackward();
          renderAll();
        } catch (err) {
          notify(err.message, 'error');
        }
      });
    }

    if (el.btnPieStop) {
      el.btnPieStop.addEventListener('click', () => {
        try {
          const rep = session.pie.stopAndRestore();
          notify(
            rep.exact_match ? 'PIE stopped · exact pre-play hash restored' : 'PIE restore mismatch',
            rep.exact_match ? 'ok' : 'error'
          );
          renderAll();
        } catch (err) {
          notify(err.message, 'error');
        }
      });
    }

    if (el.scrubberRange) {
      el.scrubberRange.addEventListener('input', () => {
        try {
          scrubber.seek(Number(el.scrubberRange.value));
          cachedParity = scrubber.verifyHeadlessParity();
          renderPieAndScrubber();
        } catch (err) {
          notify(err.message, 'error');
        }
      });
    }

    renderScripts();
    renderPaletteCanvas();
    setActiveTab(activeTab);
    renderAll();
  }

  if (typeof document !== 'undefined') {
    if (document.readyState === 'loading') {
      document.addEventListener('DOMContentLoaded', bootEditorUI);
    } else {
      bootEditorUI();
    }
  }
})(typeof globalThis !== 'undefined' ? globalThis : this);
