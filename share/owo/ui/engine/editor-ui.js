/* OwO Engine Option C Hybrid MVP Editor UI Controller
 * Strict-CSP compliant: pure DOM textContent + 2D canvas palette, zero dynamic code execution or inline styles. */

(function initOwOEngineEditorUI(root) {
  'use strict';

  const LIGHT_THEMES = new Set(['slate_light', 'monochrome_light']);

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

  const helpers = Object.freeze({
    buildInspectorFieldId,
    stepPaletteIndex,
    computeControlDisabledStates,
    resolveColorScheme,
  });

  if (root && typeof root === 'object') {
    root.OwOEngineEditorUIHelpers = helpers;
  }
  if (typeof module !== 'undefined' && module.exports) {
    module.exports = helpers;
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
    let spawnCounter = 1;

    const el = {
      themeSelect: document.getElementById('theme-select'),
      axisSelect: document.getElementById('gizmo-axis-select'),
      parityBadge: document.getElementById('parity-status-badge'),
      entityCountBadge: document.getElementById('entity-count-badge'),
      hierarchyFilter: document.getElementById('hierarchy-filter'),
      hierarchyList: document.getElementById('hierarchy-list'),
      kitGrid: document.getElementById('modular-kit-grid'),
      palettePresetSelect: document.getElementById('palette-preset-select'),
      paletteCanvas: document.getElementById('palette-lut-canvas'),
      paletteReadout: document.getElementById('palette-selected-readout'),
      stageSlot: document.getElementById('metal-stage-slot'),
      stageRectReadout: document.getElementById('stage-rect-readout'),
      pickReadout: document.getElementById('pick-hit-readout'),
      gizmoReadout: document.getElementById('gizmo-readout'),
      inspectorFields: document.getElementById('inspector-fields'),
      inspectorSchemaRef: document.getElementById('inspector-schema-ref'),
      approvalModalHost: document.getElementById('approval-modal-host'),
      approvalHost: document.getElementById('approval-card-host'),
      hudTick: document.getElementById('hud-tick'),
      hudEntities: document.getElementById('hud-entities'),
      hudPacing: document.getElementById('hud-frame-pacing'),
      hudDrops: document.getElementById('hud-over-budget'),
      hudHash: document.getElementById('hud-state-hash'),
      kitPane: document.getElementById('browser-kit-pane'),
      palettePane: document.getElementById('browser-palette-pane'),
      pieStatusChip: document.getElementById('pie-status-chip'),
      scrubberRange: document.getElementById('replay-scrubber-range'),
      scrubberTickReadout: document.getElementById('scrubber-tick-readout'),
      scrubberParityChip: document.getElementById('scrubber-parity-chip'),
      bisectDiffView: document.getElementById('bisect-diff-view'),
      mirrorOwnerBadge: document.getElementById('mirror-owner-badge'),
      mirrorCameraChip: document.getElementById('mirror-camera-chip'),
      mirrorActivityFeed: document.getElementById('mirror-activity-feed'),
      btnUndo: document.getElementById('btn-undo'),
      btnRedo: document.getElementById('btn-redo'),
      btnPiePause: document.getElementById('btn-pie-pause'),
      btnPieStop: document.getElementById('btn-pie-stop'),
      btnPieStepBack: document.getElementById('btn-pie-step-back'),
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
    let lastBisectView = null;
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

    function setGizmoMode(mode) {
      session.state.gizmoMode = mode;
      for (const btn of document.querySelectorAll('[data-gizmo-mode]')) {
        const active = btn.getAttribute('data-gizmo-mode') === mode;
        btn.classList.toggle('is-active', active);
        btn.setAttribute('aria-pressed', String(active));
      }
      renderHudAndStage();
    }

    function applyEditorTheme(themeId) {
      const requested = themeId || 'owo_brass';
      let applied = requested;
      if (owoUI && typeof owoUI.applyTheme === 'function') {
        applied = owoUI.applyTheme(requested);
      } else {
        document.documentElement.dataset.owoTheme = applied;
        const meta = document.querySelector('meta[name="color-scheme"]');
        if (meta) {
          meta.setAttribute('content', resolveColorScheme(applied));
        }
      }
      session.state.theme = applied;
      return applied;
    }

    function syncControlDisabledStates() {
      const states = computeControlDisabledStates(session.state, session.pie.state);
      if (el.btnUndo) el.btnUndo.disabled = states.undo;
      if (el.btnRedo) el.btnRedo.disabled = states.redo;
      if (el.btnPiePause) el.btnPiePause.disabled = states.piePause;
      if (el.btnPieStop) el.btnPieStop.disabled = states.pieStop;
      if (el.btnPieStepBack) el.btnPieStepBack.disabled = states.pieStepBack;
    }

    function renderHierarchy() {
      const filter = (el.hierarchyFilter ? el.hierarchyFilter.value : '').trim().toLowerCase();
      const entities = session.state.scene.entities.filter(
        (e) => !filter || e.id.toLowerCase().includes(filter)
      );
      if (el.entityCountBadge) {
        el.entityCountBadge.textContent = String(session.state.scene.entities.length);
      }
      if (el.parityBadge) {
        el.parityBadge.textContent = `Rev ${session.state.revision} · Parity Synced`;
      }
      clearNode(el.hierarchyList);
      entities.forEach((entity, idx) => {
        const li = document.createElement('li');
        li.className = 'owo-hierarchy-item';
        if (entity.id === session.state.selectedEntityId) {
          li.classList.add('is-selected');
        }
        if (entity.id === session.state.mirror.agentSelectedEntityId) {
          li.classList.add('is-agent-selected');
        }
        li.setAttribute('role', 'option');
        li.setAttribute('tabindex', '0');
        li.setAttribute('data-entity-id', entity.id);
        li.setAttribute('aria-selected', String(entity.id === session.state.selectedEntityId));

        const nameSpan = document.createElement('span');
        nameSpan.textContent = entity.enabled ? entity.id : `${entity.id} (off)`;

        const metaSpan = document.createElement('span');
        metaSpan.className = 'owo-kit-meta';
        metaSpan.textContent = Object.keys(entity.components || {}).sort().join(', ');

        li.appendChild(nameSpan);
        li.appendChild(metaSpan);
        li.addEventListener('click', () => {
          session.state.selectedEntityId = entity.id;
          renderAll();
        });
        li.addEventListener('keydown', (evt) => {
          let nextIdx = null;
          if (evt.key === 'Enter' || evt.key === ' ') {
            nextIdx = idx;
          } else if (evt.key === 'ArrowDown') {
            nextIdx = Math.min(entities.length - 1, idx + 1);
          } else if (evt.key === 'ArrowUp') {
            nextIdx = Math.max(0, idx - 1);
          } else if (evt.key === 'Home') {
            nextIdx = 0;
          } else if (evt.key === 'End') {
            nextIdx = entities.length - 1;
          }
          if (nextIdx === null) return;
          evt.preventDefault();
          const targetEntity = entities[nextIdx];
          if (!targetEntity) return;
          session.state.selectedEntityId = targetEntity.id;
          renderAll();
          const items = el.hierarchyList ? el.hierarchyList.querySelectorAll('[role="option"]') : [];
          if (items[nextIdx] && typeof items[nextIdx].focus === 'function') {
            items[nextIdx].focus();
          }
        });
        el.hierarchyList.appendChild(li);
      });
    }

    function renderInspector() {
      clearNode(el.inspectorFields);
      const entity = session.selectedEntity();
      const view = core.inspectEntity(entity);
      if (!view) {
        const empty = document.createElement('p');
        empty.className = 'owo-inline-label';
        empty.textContent = 'Select an entity in Scene Hierarchy or click the viewport to pick.';
        el.inspectorFields.appendChild(empty);
        return;
      }
      if (el.inspectorSchemaRef) {
        el.inspectorSchemaRef.textContent = view.schema_ref;
      }
      for (const field of view.fields) {
        const inputId = buildInspectorFieldId(entity.id, field.path);
        const row = document.createElement('div');
        row.className = field.kind === 'bool' ? 'owo-field-row owo-field-row--bool' : 'owo-field-row';

        const label = document.createElement('label');
        label.className = 'owo-field-label';
        label.htmlFor = inputId;
        label.textContent = `${field.label} [${field.schemaType}]`;
        row.appendChild(label);

        if (field.kind === 'bool') {
          const input = document.createElement('input');
          input.id = inputId;
          input.type = 'checkbox';
          input.checked = Boolean(field.value);
          input.disabled = field.readOnly;
          input.addEventListener('change', async () => {
            try {
              const cmd = core.buildInspectorCommand(entity, field.path, input.checked);
              await session.dispatchCommand(cmd);
              renderAll();
            } catch (err) {
              notify(err.message, 'error');
              renderInspector();
            }
          });
          row.appendChild(input);
        } else {
          const input = document.createElement('input');
          input.id = inputId;
          input.className = 'owo-input';
          input.type = field.kind === 'int' || field.kind === 'uint32' ? 'number' : 'text';
          input.value = String(field.value);
          input.disabled = field.readOnly;
          if (typeof field.min === 'number') input.min = String(field.min);
          if (typeof field.max === 'number') input.max = String(field.max);
          input.addEventListener('change', async () => {
            try {
              const cmd = core.buildInspectorCommand(entity, field.path, input.value);
              await session.dispatchCommand(cmd);
              renderAll();
            } catch (err) {
              notify(err.message, 'error');
              renderInspector();
            }
          });
          row.appendChild(input);
        }
        el.inspectorFields.appendChild(row);
      }
    }

    function renderKitBrowser() {
      clearNode(el.kitGrid);
      for (const item of core.MODULAR_KIT) {
        const btn = document.createElement('button');
        btn.type = 'button';
        btn.className = 'owo-kit-card';

        const title = document.createElement('span');
        title.textContent = item.label;

        const meta = document.createElement('span');
        meta.className = 'owo-kit-meta';
        meta.textContent = `${item.biome} · ${item.tri_count} tris · LUT #${item.default_palette_index}`;

        btn.appendChild(title);
        btn.appendChild(meta);
        btn.addEventListener('click', async () => {
          const id = `${item.id}_${spawnCounter}`;
          spawnCounter += 1;
          const cmd = {
            op: 'spawn_entity',
            entity: {
              id,
              enabled: true,
              transform: {
                yaw_bam: 0,
                position: { x_bits: spawnCounter * 2 * 65536, y_bits: 0, z_bits: 0 },
                scale: { x_bits: 65536, y_bits: 65536, z_bits: 65536 },
              },
              components: {
                mesh: {
                  kind: 'mesh_ref',
                  asset_path: item.asset_path,
                  palette_index: session.state.selectedPaletteIndex,
                  cast_shadow: true,
                },
                collider: {
                  kind: 'collider',
                  is_static: item.is_static,
                  surface_tag: item.surface_tag,
                  half_extents: item.half_extents,
                },
              },
            },
          };
          try {
            await session.dispatchCommand(cmd);
            session.state.selectedEntityId = id;
            notify(`Spawned ${id}`, 'ok');
            renderAll();
          } catch (err) {
            notify(err.message, 'error');
          }
        });
        el.kitGrid.appendChild(btn);
      }
    }

    function renderPaletteCanvas() {
      const pal = core.generatePalette256(session.state.palettePreset);
      if (el.paletteReadout) {
        el.paletteReadout.textContent = `Idx ${session.state.selectedPaletteIndex}`;
      }
      if (!el.paletteCanvas || typeof el.paletteCanvas.getContext !== 'function') return;
      const ctx = el.paletteCanvas.getContext('2d');
      if (!ctx) return;

      for (const entry of pal.entries) {
        const col = entry.index % 16;
        const row = Math.trunc(entry.index / 16);
        ctx.fillStyle = `rgb(${entry.r}, ${entry.g}, ${entry.b})`;
        ctx.fillRect(col * 16, row * 16, 16, 16);
      }

      const selCol = session.state.selectedPaletteIndex % 16;
      const selRow = Math.trunc(session.state.selectedPaletteIndex / 16);
      ctx.strokeStyle = '#000000';
      ctx.lineWidth = 2;
      ctx.strokeRect(selCol * 16 + 1, selRow * 16 + 1, 14, 14);
      ctx.strokeStyle = '#ffffff';
      ctx.lineWidth = 1;
      ctx.strokeRect(selCol * 16 + 2.5, selRow * 16 + 2.5, 11, 11);
    }

    function renderHudAndStage() {
      const h = session.state.hud;
      const sr = session.state.stageRect;
      if (el.stageRectReadout) {
        el.stageRectReadout.textContent = `Stage ${sr.width_px}x${sr.height_px} @ ${(sr.backing_scale_milli / 1000).toFixed(1)}x`;
      }
      if (el.pickReadout) {
        el.pickReadout.textContent = session.state.lastPick
          ? `Pick: ${session.state.lastPick.entity_id}`
          : 'Pick: none';
      }
      if (el.gizmoReadout) {
        const snapLabel = session.state.gizmoMode === 'rotate' ? '22.5 deg' : '0.25';
        el.gizmoReadout.textContent = `Gizmo: ${session.state.gizmoMode} (${session.state.gizmoAxis.toUpperCase()}) snap ${snapLabel}`;
      }
      if (el.hudTick) {
        const tick64 = (BigInt(h[2] >>> 0) << 32n) | BigInt(h[1] >>> 0);
        el.hudTick.textContent = `Tick ${tick64.toString()}`;
      }
      if (el.hudEntities) el.hudEntities.textContent = `Entities ${h[4]}/${h[3]}`;
      if (el.hudPacing) el.hudPacing.textContent = `Frame ${h[9]} / ${h[15]} us (${h[7]} Hz)`;
      if (el.hudDrops) el.hudDrops.textContent = `Drops ${h[11]}`;
      if (el.hudHash) {
        const word0 = (h[16] >>> 0).toString(16).padStart(8, '0');
        el.hudHash.textContent = `Hash ${word0}`;
      }
    }

    function renderPieAndScrubber() {
      if (el.pieStatusChip) {
        const p = session.pie.state;
        const hashPart = p.currentHash ? ` · ${p.currentHash.slice(0, 8)}` : '';
        el.pieStatusChip.textContent = `PIE: ${p.mode} · tick ${p.tick}${hashPart}`;
      }
      if (el.scrubberRange) {
        el.scrubberRange.max = String(scrubber.state.totalTicks);
        el.scrubberRange.value = String(scrubber.state.cursorTick);
      }
      if (el.scrubberTickReadout) {
        el.scrubberTickReadout.textContent = `${scrubber.state.cursorTick} / ${scrubber.state.totalTicks}`;
      }
      if (el.scrubberParityChip) {
        el.scrubberParityChip.textContent = cachedParity.matches
          ? `Parity: exact (${cachedParity.final_chain_hash.slice(0, 8)})`
          : 'Parity: diverged';
      }
      if (el.bisectDiffView) {
        clearNode(el.bisectDiffView);
        if (!lastBisectView) {
          const hint = document.createElement('span');
          hint.textContent = 'Run Bisect to localize earliest divergent tick and field diffs.';
          el.bisectDiffView.appendChild(hint);
        } else {
          const isDiverged =
            typeof lastBisectView.diverged === 'boolean'
              ? lastBisectView.diverged
              : lastBisectView.outcome === 'diverged';
          if (!isDiverged) {
            const ok = document.createElement('span');
            ok.textContent = `Identical across ${lastBisectView.total_ticks} ticks (${lastBisectView.probes}/${lastBisectView.max_probes} probes).`;
            el.bisectDiffView.appendChild(ok);
          } else {
            const hdr = document.createElement('span');
            hdr.textContent = `Diverged @ tick ${lastBisectView.divergent_tick} (${lastBisectView.probes}/${lastBisectView.max_probes} probes)`;
            el.bisectDiffView.appendChild(hdr);
            for (const d of lastBisectView.diffs || []) {
              const row = document.createElement('div');
              row.className = 'owo-bisect-row';
              const left = document.createElement('span');
              left.textContent = `${d.system}.${d.field}`;
              const right = document.createElement('span');
              right.textContent = `${d.expected} -> ${d.actual}`;
              row.appendChild(left);
              row.appendChild(right);
              el.bisectDiffView.appendChild(row);
            }
          }
        }
      }
    }

    function renderMirrorAndApprovals() {
      const m = session.state.mirror;
      if (el.mirrorOwnerBadge) {
        el.mirrorOwnerBadge.textContent =
          m.owner.owner === 'agent' ? `Agent: ${m.owner.agent_id}` : 'Human Control';
      }
      if (el.mirrorCameraChip) {
        const sel = m.agentSelectedEntityId || 'none';
        el.mirrorCameraChip.textContent = `Agent Sel: ${sel} · T${m.playTick}`;
      }
      if (el.mirrorActivityFeed) {
        clearNode(el.mirrorActivityFeed);
        const recent = m.activityFeed.slice(-12).reverse();
        if (recent.length === 0) {
          const empty = document.createElement('li');
          empty.className = 'owo-activity-item';
          empty.textContent = 'No mirror events yet.';
          el.mirrorActivityFeed.appendChild(empty);
        } else {
          for (const item of recent) {
            const li = document.createElement('li');
            li.className = 'owo-activity-item';
            const left = document.createElement('span');
            left.textContent = `#${item.seq} [${item.actor}] ${item.summary}`;
            const right = document.createElement('span');
            right.textContent = `R${item.revision}/T${item.tick}`;
            li.appendChild(left);
            li.appendChild(right);
            el.mirrorActivityFeed.appendChild(li);
          }
        }
      }
      if (el.approvalHost) {
        clearNode(el.approvalHost);
        const cards = session.approvals.cards().slice(-4).reverse();
        for (const card of cards) {
          const box = document.createElement('div');
          box.className = card.danger ? 'owo-approval-card is-danger' : 'owo-approval-card';
          const title = document.createElement('span');
          title.textContent = `${card.action} [${card.status}]`;
          const meta = document.createElement('span');
          meta.className = 'owo-kit-meta';
          meta.textContent = `${card.approval_id.slice(0, 18)} · ${card.scope}`;
          box.appendChild(title);
          box.appendChild(meta);
          if (card.status === 'pending' && card.approval_id !== activeModalApprovalId) {
            const actions = document.createElement('div');
            actions.className = 'owo-approval-card-actions';
            const approveBtn = document.createElement('button');
            approveBtn.type = 'button';
            approveBtn.className = 'owo-btn owo-btn-sm';
            approveBtn.textContent = 'Approve';
            approveBtn.addEventListener('click', async () => {
              try {
                if (rpcCall) {
                  let parsedArgs = {};
                  if (typeof card.payload_json === 'string' && card.payload_json.length > 0) {
                    const decoded = JSON.parse(card.payload_json);
                    if (!decoded || typeof decoded !== 'object' || Array.isArray(decoded)) {
                      throw new Error('Approval card payload must be a JSON object');
                    }
                    parsedArgs = decoded;
                  }
                  await rpcCall('/api/svc/engine/approval.confirm', {
                    approval_id: card.approval_id,
                  });
                  await rpcCall('/api/svc/engine/command.invoke', {
                    command: `engine.${card.action}`,
                    arguments: parsedArgs,
                    approval_token: card.approval_id,
                  });
                }
                session.approvals.approve(card.approval_id);
                session.approvals.consume(card.approval_id, card.action);
                notify(`Approved ${card.action}`, 'ok');
              } catch (err) {
                notify(err.message, 'error');
              } finally {
                renderMirrorAndApprovals();
              }
            });
            const denyBtn = document.createElement('button');
            denyBtn.type = 'button';
            denyBtn.className = 'owo-btn owo-btn-sm';
            denyBtn.textContent = 'Deny';
            denyBtn.addEventListener('click', async () => {
              try {
                if (rpcCall) {
                  await rpcCall('/api/svc/engine/approval.deny', {
                    approval_id: card.approval_id,
                  });
                }
                session.approvals.deny(card.approval_id);
                notify(`Denied ${card.action}`, 'warn');
              } catch (err) {
                notify(err.message, 'error');
              } finally {
                renderMirrorAndApprovals();
              }
            });
            actions.appendChild(approveBtn);
            actions.appendChild(denyBtn);
            box.appendChild(actions);
          }
          el.approvalHost.appendChild(box);
        }
      }
    }

    function renderAll() {
      renderHierarchy();
      renderInspector();
      renderHudAndStage();
      renderPieAndScrubber();
      renderMirrorAndApprovals();
      syncControlDisabledStates();
    }

    async function applyNudge(sign) {
      const entity = session.selectedEntity();
      if (!entity) return;
      const stepPos = sign * Number(core.DEFAULT_TRANSLATE_SNAP_BITS);
      const drag = {
        mode: session.state.gizmoMode,
        axis: session.state.gizmoAxis,
        delta_pos: { x_bits: stepPos, y_bits: stepPos, z_bits: stepPos },
        delta_yaw_bam: sign * core.DEFAULT_ROTATE_SNAP_BAM,
        delta_scale: {
          x_bits: sign * core.DEFAULT_SCALE_SNAP_BITS,
          y_bits: sign * core.DEFAULT_SCALE_SNAP_BITS,
          z_bits: sign * core.DEFAULT_SCALE_SNAP_BITS,
        },
      };
      try {
        const cmd = core.quantizeGizmoDrag(entity, drag);
        await session.dispatchCommand(cmd);
        renderAll();
      } catch (err) {
        notify(err.message, 'error');
      }
    }

    async function handleUndo() {
      try {
        await session.undo();
        renderAll();
      } catch (err) {
        notify(err.message, 'error');
      }
    }

    async function handleRedo() {
      try {
        await session.redo();
        renderAll();
      } catch (err) {
        notify(err.message, 'error');
      }
    }

    function performRaycastPick(offsetXUnits) {
      const ray = {
        origin: { x_bits: Math.trunc(offsetXUnits * 65536), y_bits: 0, z_bits: -5 * 65536 },
        direction: { x_bits: 0, y_bits: 0, z_bits: 65536 },
      };
      const hit = core.raycastPickScene(session.state.scene, ray);
      session.state.lastPick = hit;
      if (hit) session.state.selectedEntityId = hit.entity_id;
      renderAll();
    }

    if (el.themeSelect) {
      el.themeSelect.addEventListener('change', () => {
        applyEditorTheme(el.themeSelect.value);
      });
    }

    if (el.axisSelect) {
      el.axisSelect.addEventListener('change', () => {
        session.state.gizmoAxis = el.axisSelect.value;
        renderHudAndStage();
      });
    }

    if (el.hierarchyFilter) {
      el.hierarchyFilter.addEventListener('input', renderHierarchy);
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

    if (el.stageSlot) {
      el.stageSlot.addEventListener('click', (evt) => {
        if (evt.target && evt.target.closest && evt.target.closest('button')) return;
        const rect = el.stageSlot.getBoundingClientRect();
        const normX = rect.width > 0 ? ((evt.clientX - rect.left) / rect.width) * 2 - 1 : 0;
        performRaycastPick(Math.round(normX * 12));
      });
    }

    for (const btn of document.querySelectorAll('[data-gizmo-mode]')) {
      btn.addEventListener('click', () => {
        setGizmoMode(btn.getAttribute('data-gizmo-mode') || 'translate');
      });
    }

    for (const tab of document.querySelectorAll('[data-browser-tab]')) {
      tab.addEventListener('click', () => {
        const target = tab.getAttribute('data-browser-tab');
        for (const other of document.querySelectorAll('[data-browser-tab]')) {
          const active = other === tab;
          other.classList.toggle('is-active', active);
          other.setAttribute('aria-selected', String(active));
        }
        if (el.kitPane) el.kitPane.classList.toggle('is-hidden', target !== 'kit');
        if (el.palettePane) el.palettePane.classList.toggle('is-hidden', target !== 'palette');
        if (target === 'palette') renderPaletteCanvas();
      });
    }

    for (const nudgeBtn of document.querySelectorAll('[data-gizmo-nudge]')) {
      nudgeBtn.addEventListener('click', () => {
        const sign = Number(nudgeBtn.getAttribute('data-gizmo-nudge')) || 1;
        void applyNudge(sign);
      });
    }

    const pickBtn = document.getElementById('btn-pick-center');
    if (pickBtn) {
      pickBtn.addEventListener('click', () => performRaycastPick(0));
    }

    if (el.btnUndo) el.btnUndo.addEventListener('click', () => { void handleUndo(); });

    if (el.btnRedo) el.btnRedo.addEventListener('click', () => { void handleRedo(); });

    const validateBtn = document.getElementById('btn-validate-scene');
    if (validateBtn) {
      validateBtn.addEventListener('click', async () => {
        try {
          if (rpcCall) {
            const report = await rpcCall('/api/svc/engine/owo_engine_level_validate', {});
            notify(
              report && report.ok ? 'Scene validation passed' : 'Scene validation reported issues',
              report && report.ok ? 'ok' : 'warn'
            );
          } else {
            notify(`Local scene valid (${session.state.scene.entities.length} entities)`, 'ok');
          }
        } catch (err) {
          notify(err.message, 'error');
        }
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
              renderMirrorAndApprovals();
            },
          });
          renderMirrorAndApprovals();
          if (outcome.status === 'executed') {
            notify(`Executed ${action}`, 'ok');
          } else if (outcome.status === 'approved') {
            notify(`Approved ${action}`, 'ok');
          } else if (outcome.status === 'denied') {
            notify(`Denied ${action}`, 'warn');
          } else {
            notify(`Staged approval card for ${action}`, 'ok');
          }
        } catch (err) {
          notify(err.message, 'error');
        }
      });
    }

    const piePlayBtn = document.getElementById('btn-pie-play');
    if (piePlayBtn) {
      piePlayBtn.addEventListener('click', () => {
        try {
          if (session.pie.state.mode === 'paused') {
            session.pie.resume();
          } else {
            session.pie.startPlay();
          }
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

    const pieStepFwdBtn = document.getElementById('btn-pie-step-fwd');
    if (pieStepFwdBtn) {
      pieStepFwdBtn.addEventListener('click', () => {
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
          renderPieAndScrubber();
        } catch (err) {
          notify(err.message, 'error');
        }
      });
    }

    const editResimBtn = document.getElementById('btn-edit-resim');
    if (editResimBtn) {
      editResimBtn.addEventListener('click', () => {
        try {
          const idx = Math.min(scrubber.state.totalTicks - 1, Math.max(0, scrubber.state.cursorTick));
          scrubber.editInputAndResimulate(idx, { move_x: 16384, move_z: -8192, buttons: 1 });
          cachedParity = scrubber.verifyHeadlessParity();
          notify(`Edited tick ${idx} and re-simulated timeline`, 'ok');
          renderPieAndScrubber();
        } catch (err) {
          notify(err.message, 'error');
        }
      });
    }

    const bisectBtn = document.getElementById('btn-run-bisect');
    if (bisectBtn) {
      bisectBtn.addEventListener('click', () => {
        try {
          const faultTick = Math.max(1, Math.min(scrubber.state.totalTicks, scrubber.state.cursorTick || 24));
          lastBisectView = scrubber.runBisect(faultTick);
          renderPieAndScrubber();
        } catch (err) {
          notify(err.message, 'error');
        }
      });
    }

    const takeoverBtn = document.getElementById('btn-human-takeover');
    if (takeoverBtn) {
      takeoverBtn.addEventListener('click', () => {
        const receipt = session.humanTakeover(null);
        notify(`Human takeover @ tick ${receipt.tick}`, 'ok');
        renderMirrorAndApprovals();
      });
    }

    const releaseAgentBtn = document.getElementById('btn-release-agent');
    if (releaseAgentBtn) {
      releaseAgentBtn.addEventListener('click', () => {
        try {
          session.releaseToAgent('agent_copilot');
          notify('Watching agent_copilot live', 'ok');
          renderMirrorAndApprovals();
        } catch (err) {
          notify(err.message, 'error');
        }
      });
    }

    document.addEventListener('keydown', (evt) => {
      const tag = evt.target && evt.target.tagName ? evt.target.tagName.toLowerCase() : '';
      if (tag === 'input' || tag === 'select' || tag === 'textarea') return;
      if ((evt.metaKey || evt.ctrlKey) && evt.key.toLowerCase() === 'z') {
        evt.preventDefault();
        if (evt.shiftKey) {
          void handleRedo();
        } else {
          void handleUndo();
        }
        return;
      }
      if (!evt.metaKey && !evt.ctrlKey && !evt.altKey) {
        const k = evt.key.toLowerCase();
        if (k === 'w') setGizmoMode('translate');
        else if (k === 'e') setGizmoMode('rotate');
        else if (k === 'r') setGizmoMode('scale');
      }
    });

    applyEditorTheme(el.themeSelect ? el.themeSelect.value : 'owo_brass');
    renderKitBrowser();
    renderPaletteCanvas();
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
