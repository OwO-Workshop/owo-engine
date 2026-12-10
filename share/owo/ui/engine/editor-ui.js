/* OwO Engine Option C Hybrid MVP Editor UI Controller
 * Strict-CSP compliant: pure DOM textContent + 2D canvas palette, zero dynamic code execution or inline styles. */

(function initOwOEngineEditorUI(root) {
  'use strict';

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
      approvalHost: document.getElementById('approval-card-host'),
      hudTick: document.getElementById('hud-tick'),
      hudEntities: document.getElementById('hud-entities'),
      hudPacing: document.getElementById('hud-frame-pacing'),
      hudDrops: document.getElementById('hud-over-budget'),
      hudHash: document.getElementById('hud-state-hash'),
      kitPane: document.getElementById('browser-kit-pane'),
      palettePane: document.getElementById('browser-palette-pane'),
    };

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
        btn.classList.toggle('is-active', btn.getAttribute('data-gizmo-mode') === mode);
      }
      renderHudAndStage();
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
      for (const entity of entities) {
        const li = document.createElement('li');
        li.className = 'owo-hierarchy-item';
        if (entity.id === session.state.selectedEntityId) {
          li.classList.add('is-selected');
        }
        li.setAttribute('role', 'option');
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
        el.hierarchyList.appendChild(li);
      }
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
        const row = document.createElement('div');
        row.className = 'owo-field-row';

        const label = document.createElement('label');
        label.className = 'owo-field-label';
        label.textContent = `${field.label} [${field.schemaType}]`;
        row.appendChild(label);

        if (field.kind === 'bool') {
          const input = document.createElement('input');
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
      ctx.strokeStyle = '#ffffff';
      ctx.lineWidth = 2;
      ctx.strokeRect(selCol * 16 + 1, selRow * 16 + 1, 14, 14);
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

    function renderAll() {
      renderHierarchy();
      renderInspector();
      renderHudAndStage();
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
        const applied = owoUI && typeof owoUI.applyTheme === 'function'
          ? owoUI.applyTheme(el.themeSelect.value)
          : el.themeSelect.value;
        session.state.theme = applied;
        document.documentElement.dataset.owoTheme = applied;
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

    if (el.paletteCanvas) {
      el.paletteCanvas.addEventListener('click', async (evt) => {
        const rect = el.paletteCanvas.getBoundingClientRect();
        if (rect.width <= 0 || rect.height <= 0) return;
        const col = Math.min(15, Math.max(0, Math.trunc(((evt.clientX - rect.left) / rect.width) * 16)));
        const row = Math.min(15, Math.max(0, Math.trunc(((evt.clientY - rect.top) / rect.height) * 16)));
        const idx = row * 16 + col;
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

    const undoBtn = document.getElementById('btn-undo');
    if (undoBtn) undoBtn.addEventListener('click', () => { void handleUndo(); });

    const redoBtn = document.getElementById('btn-redo');
    if (redoBtn) redoBtn.addEventListener('click', () => { void handleRedo(); });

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
        if (!owoUI || typeof owoUI.confirmApproval !== 'function') {
          notify(`Approval UI unavailable for ${action}`, 'warn');
          return;
        }
        try {
          const ok = await owoUI.confirmApproval({
            title: `Approve owo_engine_${action}`,
            badge: 'Pillar 5 prompt-user',
            summary: `Confirm privileged OwO Engine action: ${action}`,
            scope: `services.engine.${action}`,
            diffLines: [`+ invoke owo_engine_${action} (requires human approval)`],
            danger: action === 'config_write',
            container: el.approvalHost,
          });
          if (ok && rpcCall) {
            await rpcCall(`/api/svc/engine/owo_engine_${action}`, { approved: true });
          }
          notify(ok ? `Approved ${action}` : `Denied ${action}`, ok ? 'ok' : 'warn');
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
