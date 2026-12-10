/* OwO Engine Option C Hybrid MVP Editor Core (Strict-CSP, zero eval, zero innerHTML).
 * Pure integer/BigInt picking & gizmo math matching crates/owo-engine-editor-ir 1:1. */

(function initOwOEngineEditorCore(root, factory) {
  'use strict';
  if (typeof module === 'object' && module.exports) {
    module.exports = factory();
  } else {
    root.OwOEngineEditorCore = factory();
  }
})(typeof globalThis !== 'undefined' ? globalThis : this, function createEditorCore() {
  'use strict';

  const FIXED_SCALE = 65536n;
  const MAX_LOCAL_COORD_BITS = 16384n * FIXED_SCALE;
  const DEFAULT_TRANSLATE_SNAP_BITS = 16384n; // 0.25 units
  const DEFAULT_ROTATE_SNAP_BAM = 0x10000000; // 22.5 deg (1/16 turn)
  const DEFAULT_SCALE_SNAP_BITS = 16384; // 0.25
  const MIN_GIZMO_SCALE_BITS = 4096;
  const MAX_GIZMO_SCALE_BITS = 16 * 65536;
  const FRAME_BUDGET_60HZ_US = 16667;
  const FRAME_BUDGET_120HZ_US = 8333;
  const HUD_SLOT_COUNT = 40;
  const HUD_SCHEMA_VERSION = 1;

  const OWO_THEMES = Object.freeze([
    'owo_brass',
    'midnight',
    'nord',
    'gruvbox',
    'catppuccin',
    'tokyo_night',
    'monochrome_dark',
    'slate_light',
    'monochrome_light',
  ]);

  const MODULAR_KIT = Object.freeze([
    Object.freeze({
      id: 'kit_box',
      label: 'Crate Block',
      biome: 'retro',
      asset_path: 'meshes/kit_box.glb',
      tri_count: 12,
      default_palette_index: 24,
      half_extents: { x_bits: 65536, y_bits: 65536, z_bits: 65536 },
      is_static: true,
      surface_tag: 1,
    }),
    Object.freeze({
      id: 'kit_ramp',
      label: 'Stunt Ramp',
      biome: 'dunes',
      asset_path: 'meshes/kit_ramp.glb',
      tri_count: 48,
      default_palette_index: 72,
      half_extents: { x_bits: 196608, y_bits: 65536, z_bits: 262144 },
      is_static: true,
      surface_tag: 2,
    }),
    Object.freeze({
      id: 'kit_canyon_arch',
      label: 'Red-Rock Arch',
      biome: 'canyon',
      asset_path: 'meshes/kit_canyon_arch.glb',
      tri_count: 280,
      default_palette_index: 40,
      half_extents: { x_bits: 393216, y_bits: 262144, z_bits: 131072 },
      is_static: true,
      surface_tag: 3,
    }),
    Object.freeze({
      id: 'kit_pine_prop',
      label: 'Alpine Pine',
      biome: 'alpine',
      asset_path: 'meshes/kit_pine_prop.glb',
      tri_count: 164,
      default_palette_index: 120,
      half_extents: { x_bits: 65536, y_bits: 262144, z_bits: 65536 },
      is_static: true,
      surface_tag: 4,
    }),
    Object.freeze({
      id: 'kit_glacier_bridge',
      label: 'Glacier Bridge',
      biome: 'glacier',
      asset_path: 'meshes/kit_glacier_bridge.glb',
      tri_count: 220,
      default_palette_index: 196,
      half_extents: { x_bits: 262144, y_bits: 65536, z_bits: 393216 },
      is_static: true,
      surface_tag: 5,
    }),
    Object.freeze({
      id: 'kit_pillar',
      label: 'Stone Pillar',
      biome: 'canyon',
      asset_path: 'meshes/kit_pillar.glb',
      tri_count: 96,
      default_palette_index: 56,
      half_extents: { x_bits: 65536, y_bits: 327680, z_bits: 65536 },
      is_static: true,
      surface_tag: 3,
    }),
  ]);

  function toBigIntSafe(v) {
    if (typeof v === 'bigint') return v;
    if (typeof v === 'number' && Number.isFinite(v)) return BigInt(Math.trunc(v));
    if (typeof v === 'string' && /^-?\d+$/.test(v.trim())) return BigInt(v.trim());
    return 0n;
  }

  function clampBigInt(v, min, max) {
    if (v < min) return min;
    if (v > max) return max;
    return v;
  }

  function clampInt(v, min, max) {
    const n = Math.trunc(Number(v) || 0);
    if (n < min) return min;
    if (n > max) return max;
    return n;
  }

  function snapBigInt(value, step) {
    const v = toBigIntSafe(value);
    const s = toBigIntSafe(step);
    if (s <= 1n) return v;
    const half = s / 2n;
    const adjusted = v >= 0n ? v + half : v - half;
    return (adjusted / s) * s;
  }

  function snapBam(angle, step) {
    const a = (Math.trunc(Number(angle) || 0) >>> 0);
    const s = (Math.trunc(Number(step) || 0) >>> 0);
    if (s <= 1) return a;
    const a64 = BigInt(a);
    const s64 = BigInt(s);
    const rounded = ((a64 + s64 / 2n) / s64) * s64;
    return Number(rounded & 0xffffffffn) >>> 0;
  }

  function isSafeRelativeAssetPath(p) {
    if (typeof p !== 'string' || p.length === 0 || p.length > 256) return false;
    if (p.startsWith('/') || p.startsWith('\\') || p.includes('\0') || p.includes('..')) {
      return false;
    }
    return /^[A-Za-z0-9._/-]+$/.test(p);
  }

  function isValidIdentifier(id) {
    return typeof id === 'string' && /^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$/.test(id);
  }

  function scaledHalfExtent(baseBits, scaleBits) {
    const base = BigInt(Math.abs(Math.trunc(Number(baseBits) || 0)));
    const scale = BigInt(Math.abs(Math.trunc(Number(scaleBits) || 0)));
    const prod = (base * scale) >> 16n;
    if (prod <= 0n) return FIXED_SCALE;
    return prod > MAX_LOCAL_COORD_BITS ? MAX_LOCAL_COORD_BITS : prod;
  }

  function entityAabb(entity) {
    const comps = entity && entity.components ? Object.values(entity.components) : [];
    const volume = comps.find((c) => c && (c.kind === 'collider' || c.kind === 'trigger'));
    const base = volume && volume.half_extents
      ? volume.half_extents
      : { x_bits: 65536, y_bits: 65536, z_bits: 65536 };
    const scale = (entity && entity.transform && entity.transform.scale) || {
      x_bits: 65536,
      y_bits: 65536,
      z_bits: 65536,
    };
    const pos = (entity && entity.transform && entity.transform.position) || {
      x_bits: 0,
      y_bits: 0,
      z_bits: 0,
    };

    const hx = scaledHalfExtent(base.x_bits, scale.x_bits);
    const hy = scaledHalfExtent(base.y_bits, scale.y_bits);
    const hz = scaledHalfExtent(base.z_bits, scale.z_bits);
    const px = toBigIntSafe(pos.x_bits);
    const py = toBigIntSafe(pos.y_bits);
    const pz = toBigIntSafe(pos.z_bits);

    return {
      min: { x_bits: px - hx, y_bits: py - hy, z_bits: pz - hz },
      max: { x_bits: px + hx, y_bits: py + hy, z_bits: pz + hz },
    };
  }

  function intersectRayAabb(aabb, ray) {
    const dx = toBigIntSafe(ray.direction.x_bits);
    const dy = toBigIntSafe(ray.direction.y_bits);
    const dz = toBigIntSafe(ray.direction.z_bits);
    if (dx === 0n && dy === 0n && dz === 0n) return null;

    let tMin = 0n;
    let tMax = (1n << 62n) - 1n;

    const axes = [
      [toBigIntSafe(ray.origin.x_bits), dx, aabb.min.x_bits, aabb.max.x_bits],
      [toBigIntSafe(ray.origin.y_bits), dy, aabb.min.y_bits, aabb.max.y_bits],
      [toBigIntSafe(ray.origin.z_bits), dz, aabb.min.z_bits, aabb.max.z_bits],
    ];

    for (const [orig, d, bmin, bmax] of axes) {
      if (d === 0n) {
        if (orig < bmin || orig > bmax) return null;
        continue;
      }
      const t0 = ((bmin - orig) * FIXED_SCALE) / d;
      const t1 = ((bmax - orig) * FIXED_SCALE) / d;
      const near = t0 <= t1 ? t0 : t1;
      const far = t0 <= t1 ? t1 : t0;
      if (near > tMin) tMin = near;
      if (far < tMax) tMax = far;
      if (tMax < tMin) return null;
    }

    return tMin;
  }

  function raycastPickScene(scene, ray) {
    if (!scene || !Array.isArray(scene.entities)) return null;
    let best = null;
    for (const entity of scene.entities) {
      if (!entity || !entity.enabled) continue;
      const t = intersectRayAabb(entityAabb(entity), ray);
      if (t === null) continue;
      if (
        best === null ||
        t < best.distance_bits ||
        (t === best.distance_bits && entity.id < best.entity_id)
      ) {
        best = { entity_id: entity.id, distance_bits: t };
      }
    }
    return best;
  }

  function axisMask(axis) {
    switch (axis) {
      case 'x': return [true, false, false];
      case 'y': return [false, true, false];
      case 'z': return [false, false, true];
      case 'xy': return [true, true, false];
      case 'xz': return [true, false, true];
      case 'yz': return [false, true, true];
      default: return [true, true, true];
    }
  }

  function quantizeGizmoDrag(entity, drag, snapConfig) {
    const snap = Object.assign(
      {
        translate_grid_bits: DEFAULT_TRANSLATE_SNAP_BITS,
        rotate_snap_bam: DEFAULT_ROTATE_SNAP_BAM,
        scale_step_bits: DEFAULT_SCALE_SNAP_BITS,
      },
      snapConfig || {}
    );

    const next = {
      yaw_bam: (entity.transform.yaw_bam >>> 0),
      position: {
        x_bits: Number(toBigIntSafe(entity.transform.position.x_bits)),
        y_bits: Number(toBigIntSafe(entity.transform.position.y_bits)),
        z_bits: Number(toBigIntSafe(entity.transform.position.z_bits)),
      },
      scale: {
        x_bits: Math.trunc(entity.transform.scale.x_bits),
        y_bits: Math.trunc(entity.transform.scale.y_bits),
        z_bits: Math.trunc(entity.transform.scale.z_bits),
      },
    };

    let maxHx = 0n;
    let maxHy = 0n;
    let maxHz = 0n;
    for (const comp of Object.values(entity.components || {})) {
      if (comp && (comp.kind === 'collider' || comp.kind === 'trigger') && comp.half_extents) {
        const hx = BigInt(Math.abs(Math.trunc(comp.half_extents.x_bits || 0)));
        const hy = BigInt(Math.abs(Math.trunc(comp.half_extents.y_bits || 0)));
        const hz = BigInt(Math.abs(Math.trunc(comp.half_extents.z_bits || 0)));
        if (hx > maxHx) maxHx = hx;
        if (hy > maxHy) maxHy = hy;
        if (hz > maxHz) maxHz = hz;
      }
    }
    const limX = MAX_LOCAL_COORD_BITS > maxHx ? MAX_LOCAL_COORD_BITS - maxHx : 0n;
    const limY = MAX_LOCAL_COORD_BITS > maxHy ? MAX_LOCAL_COORD_BITS - maxHy : 0n;
    const limZ = MAX_LOCAL_COORD_BITS > maxHz ? MAX_LOCAL_COORD_BITS - maxHz : 0n;

    const [mx, my, mz] = axisMask(drag.axis || 'all');

    if (drag.mode === 'translate') {
      const step = toBigIntSafe(snap.translate_grid_bits);
      const d = drag.delta_pos || { x_bits: 0, y_bits: 0, z_bits: 0 };
      if (mx) {
        const raw = toBigIntSafe(next.position.x_bits) + toBigIntSafe(d.x_bits);
        next.position.x_bits = Number(clampBigInt(snapBigInt(raw, step), -limX, limX));
      }
      if (my) {
        const raw = toBigIntSafe(next.position.y_bits) + toBigIntSafe(d.y_bits);
        next.position.y_bits = Number(clampBigInt(snapBigInt(raw, step), -limY, limY));
      }
      if (mz) {
        const raw = toBigIntSafe(next.position.z_bits) + toBigIntSafe(d.z_bits);
        next.position.z_bits = Number(clampBigInt(snapBigInt(raw, step), -limZ, limZ));
      }
    } else if (drag.mode === 'rotate') {
      const delta = toBigIntSafe(drag.delta_yaw_bam || 0);
      const mod32 = 1n << 32n;
      const wrapped = Number((((BigInt(next.yaw_bam) + delta) % mod32) + mod32) % mod32) >>> 0;
      next.yaw_bam = snapBam(wrapped, snap.rotate_snap_bam);
    } else if (drag.mode === 'scale') {
      const step = BigInt(Math.max(0, Math.trunc(snap.scale_step_bits)));
      const d = drag.delta_scale || { x_bits: 0, y_bits: 0, z_bits: 0 };
      if (mx) {
        const raw = BigInt(next.scale.x_bits) + toBigIntSafe(d.x_bits);
        next.scale.x_bits = clampInt(Number(snapBigInt(raw, step)), MIN_GIZMO_SCALE_BITS, MAX_GIZMO_SCALE_BITS);
      }
      if (my) {
        const raw = BigInt(next.scale.y_bits) + toBigIntSafe(d.y_bits);
        next.scale.y_bits = clampInt(Number(snapBigInt(raw, step)), MIN_GIZMO_SCALE_BITS, MAX_GIZMO_SCALE_BITS);
      }
      if (mz) {
        const raw = BigInt(next.scale.z_bits) + toBigIntSafe(d.z_bits);
        next.scale.z_bits = clampInt(Number(snapBigInt(raw, step)), MIN_GIZMO_SCALE_BITS, MAX_GIZMO_SCALE_BITS);
      }
    }

    return {
      op: 'set_transform',
      id: entity.id,
      transform: next,
    };
  }

  function interpChannel(base, accent, ramp, shade, phase) {
    const rampShift = ((ramp + phase) % 16) * 4;
    const lo = Math.min(220, base + rampShift);
    const hi = Math.min(255, accent + Math.trunc(rampShift / 2));
    const blended = hi >= lo
      ? lo + Math.trunc(((hi - lo) * shade) / 15)
      : lo - Math.trunc(((lo - hi) * shade) / 15);
    return clampInt(blended, 0, 255);
  }

  function generatePalette256(preset) {
    const anchors = {
      canyon: [48, 22, 16, 228, 122, 68],
      dunes: [58, 44, 24, 242, 206, 132],
      alpine: [20, 42, 26, 138, 198, 118],
      glacier: [22, 38, 58, 196, 232, 250],
      retro: [28, 24, 44, 236, 184, 96],
    };
    const key = Object.prototype.hasOwnProperty.call(anchors, preset) ? preset : 'retro';
    const [br, bg, bb, ar, ag, ab] = anchors[key];
    const entries = [];
    for (let idx = 0; idx < 256; idx += 1) {
      const ramp = Math.trunc(idx / 16);
      const shade = idx % 16;
      entries.push({
        index: idx,
        r: interpChannel(br, ar, ramp, shade, 0),
        g: interpChannel(bg, ag, ramp, shade, 5),
        b: interpChannel(bb, ab, ramp, shade, 11),
      });
    }
    return { preset: key, entries };
  }

  function inspectEntity(entity) {
    if (!entity) return null;
    const fields = [
      { path: 'id', label: 'Entity ID', schemaType: 'EntityIr.id', kind: 'text', readOnly: true, value: entity.id },
      { path: 'enabled', label: 'Enabled', schemaType: 'EntityIr.enabled', kind: 'bool', readOnly: false, value: Boolean(entity.enabled) },
      { path: 'transform.position.x_bits', label: 'Position X (I48F16)', schemaType: 'IrWorldVec3', kind: 'int', readOnly: false, min: -Number(MAX_LOCAL_COORD_BITS), max: Number(MAX_LOCAL_COORD_BITS), value: entity.transform.position.x_bits },
      { path: 'transform.position.y_bits', label: 'Position Y (I48F16)', schemaType: 'IrWorldVec3', kind: 'int', readOnly: false, min: -Number(MAX_LOCAL_COORD_BITS), max: Number(MAX_LOCAL_COORD_BITS), value: entity.transform.position.y_bits },
      { path: 'transform.position.z_bits', label: 'Position Z (I48F16)', schemaType: 'IrWorldVec3', kind: 'int', readOnly: false, min: -Number(MAX_LOCAL_COORD_BITS), max: Number(MAX_LOCAL_COORD_BITS), value: entity.transform.position.z_bits },
      { path: 'transform.yaw_bam', label: 'Yaw (BAM u32)', schemaType: 'TransformIr.yaw_bam', kind: 'uint32', readOnly: false, min: 0, max: 0xffffffff, value: entity.transform.yaw_bam >>> 0 },
      { path: 'transform.scale.x_bits', label: 'Scale X (I16F16)', schemaType: 'IrFixedVec3', kind: 'int', readOnly: false, min: MIN_GIZMO_SCALE_BITS, max: MAX_GIZMO_SCALE_BITS, value: entity.transform.scale.x_bits },
      { path: 'transform.scale.y_bits', label: 'Scale Y (I16F16)', schemaType: 'IrFixedVec3', kind: 'int', readOnly: false, min: MIN_GIZMO_SCALE_BITS, max: MAX_GIZMO_SCALE_BITS, value: entity.transform.scale.y_bits },
      { path: 'transform.scale.z_bits', label: 'Scale Z (I16F16)', schemaType: 'IrFixedVec3', kind: 'int', readOnly: false, min: MIN_GIZMO_SCALE_BITS, max: MAX_GIZMO_SCALE_BITS, value: entity.transform.scale.z_bits },
    ];

    for (const [key, comp] of Object.entries(entity.components || {})) {
      if (comp.kind === 'mesh_ref') {
        fields.push(
          { path: `components.${key}.asset_path`, label: `${key}: Mesh Asset`, schemaType: 'ComponentIr::MeshRef.asset_path', kind: 'asset_path', readOnly: false, value: comp.asset_path },
          { path: `components.${key}.palette_index`, label: `${key}: Palette Index`, schemaType: 'ComponentIr::MeshRef.palette_index', kind: 'int', readOnly: false, min: 0, max: 255, value: comp.palette_index },
          { path: `components.${key}.cast_shadow`, label: `${key}: Cast Shadow`, schemaType: 'ComponentIr::MeshRef.cast_shadow', kind: 'bool', readOnly: false, value: Boolean(comp.cast_shadow) }
        );
      } else if (comp.kind === 'tag') {
        fields.push({ path: `components.${key}.value`, label: `${key}: Tag`, schemaType: 'ComponentIr::Tag.value', kind: 'text', readOnly: false, value: comp.value });
      }
    }

    return {
      entity_id: entity.id,
      schema_ref: '#/definitions/EntityIr',
      fields,
    };
  }

  function buildInspectorCommand(entity, path, rawValue) {
    if (!entity) throw new Error('no entity selected');
    if (path === 'enabled') {
      return { op: 'set_entity_enabled', id: entity.id, enabled: Boolean(rawValue) };
    }
    if (path.startsWith('transform.')) {
      const next = JSON.parse(JSON.stringify(entity.transform));
      if (path === 'transform.yaw_bam') {
        const n = Math.trunc(Number(rawValue));
        if (!Number.isFinite(n) || n < 0 || n > 0xffffffff) {
          throw new Error('yaw_bam out of u32 bounds');
        }
        next.yaw_bam = n >>> 0;
      } else if (path.startsWith('transform.position.')) {
        const axis = path.split('.')[2];
        const bits = toBigIntSafe(rawValue);
        if (bits < -MAX_LOCAL_COORD_BITS || bits > MAX_LOCAL_COORD_BITS) {
          throw new Error(`position ${axis} exceeds |coord| <= 16384`);
        }
        next.position[axis] = Number(bits);
      } else if (path.startsWith('transform.scale.')) {
        const axis = path.split('.')[2];
        const bits = clampInt(rawValue, MIN_GIZMO_SCALE_BITS, MAX_GIZMO_SCALE_BITS);
        next.scale[axis] = bits;
      } else {
        throw new Error(`unknown transform field: ${path}`);
      }
      return { op: 'set_transform', id: entity.id, transform: next };
    }
    if (path.startsWith('components.')) {
      const parts = path.split('.');
      const key = parts[1];
      const prop = parts[2];
      if (!isValidIdentifier(key) || !entity.components || !entity.components[key]) {
        throw new Error(`component '${key}' not found`);
      }
      const nextComp = JSON.parse(JSON.stringify(entity.components[key]));
      if (prop === 'asset_path' || prop === 'script_path') {
        if (!isSafeRelativeAssetPath(String(rawValue))) {
          throw new Error('asset path failed relative path guard');
        }
        nextComp[prop] = String(rawValue);
      } else if (prop === 'palette_index') {
        const idx = Math.trunc(Number(rawValue));
        if (!Number.isFinite(idx) || idx < 0 || idx > 255) {
          throw new Error('palette_index must be in 0..=255');
        }
        nextComp.palette_index = idx;
      } else if (prop === 'cast_shadow' || prop === 'is_static') {
        nextComp[prop] = Boolean(rawValue);
      } else if (prop === 'value') {
        nextComp.value = String(rawValue).slice(0, 128);
      } else {
        throw new Error(`unsupported component property: ${prop}`);
      }
      return { op: 'set_component', id: entity.id, key, component: nextComp };
    }
    throw new Error(`unsupported inspector path: ${path}`);
  }

  function createDefaultScene() {
    return {
      schema_version: 1,
      name: 'sxs_editor_mvp',
      world_seed: 42,
      entities: [
        {
          id: 'hero_sxs',
          enabled: true,
          transform: {
            yaw_bam: 0,
            position: { x_bits: 0, y_bits: 0, z_bits: 0 },
            scale: { x_bits: 65536, y_bits: 65536, z_bits: 65536 },
          },
          components: {
            mesh: { kind: 'mesh_ref', asset_path: 'meshes/kit_box.glb', palette_index: 24, cast_shadow: true },
            collider: { kind: 'collider', is_static: false, surface_tag: 1, half_extents: { x_bits: 65536, y_bits: 65536, z_bits: 65536 } },
            role: { kind: 'tag', value: 'hero' },
          },
        },
        {
          id: 'ramp_01',
          enabled: true,
          transform: {
            yaw_bam: 0,
            position: { x_bits: 0, y_bits: 0, z_bits: 10 * 65536 },
            scale: { x_bits: 65536, y_bits: 65536, z_bits: 65536 },
          },
          components: {
            mesh: { kind: 'mesh_ref', asset_path: 'meshes/kit_ramp.glb', palette_index: 72, cast_shadow: true },
            collider: { kind: 'collider', is_static: true, surface_tag: 2, half_extents: { x_bits: 196608, y_bits: 65536, z_bits: 262144 } },
          },
        },
        {
          id: 'arch_01',
          enabled: true,
          transform: {
            yaw_bam: 0,
            position: { x_bits: 12 * 65536, y_bits: 0, z_bits: 0 },
            scale: { x_bits: 65536, y_bits: 65536, z_bits: 65536 },
          },
          components: {
            mesh: { kind: 'mesh_ref', asset_path: 'meshes/kit_canyon_arch.glb', palette_index: 40, cast_shadow: true },
            collider: { kind: 'collider', is_static: true, surface_tag: 3, half_extents: { x_bits: 393216, y_bits: 262144, z_bits: 131072 } },
          },
        },
      ],
    };
  }

  function createEditorSession(options) {
    const opts = options || {};
    const rpcCall = typeof opts.rpcCall === 'function' ? opts.rpcCall : null;
    const hudBuffer = new Int32Array(HUD_SLOT_COUNT);
    hudBuffer[0] = HUD_SCHEMA_VERSION;
    hudBuffer[7] = 120;
    hudBuffer[15] = FRAME_BUDGET_120HZ_US;

    const state = {
      scene: opts.initialScene ? JSON.parse(JSON.stringify(opts.initialScene)) : createDefaultScene(),
      revision: 0,
      undoStack: [],
      redoStack: [],
      selectedEntityId: 'hero_sxs',
      gizmoMode: 'translate',
      gizmoAxis: 'xz',
      palettePreset: 'retro',
      selectedPaletteIndex: 24,
      theme: 'owo_brass',
      viewportPath: 'docked_metal_stage',
      stageRect: {
        seq: 0,
        x_px: 0,
        y_px: 0,
        width_px: 1280,
        height_px: 720,
        backing_scale_milli: 2000,
        visible: true,
        mux_frontmost: true,
      },
      lastPick: null,
      hud: hudBuffer,
    };

    function applyLocalCommand(cmd) {
      const prev = JSON.stringify(state.scene);
      const next = JSON.parse(prev);
      if (cmd.op === 'spawn_entity') {
        if (!isValidIdentifier(cmd.entity.id)) throw new Error('invalid entity id');
        if (next.entities.some((e) => e.id === cmd.entity.id)) throw new Error('duplicate entity id');
        next.entities.push(JSON.parse(JSON.stringify(cmd.entity)));
      } else if (cmd.op === 'despawn_entity') {
        const idx = next.entities.findIndex((e) => e.id === cmd.id);
        if (idx === -1) throw new Error(`entity '${cmd.id}' not found`);
        next.entities.splice(idx, 1);
      } else if (cmd.op === 'set_transform') {
        const ent = next.entities.find((e) => e.id === cmd.id);
        if (!ent) throw new Error(`entity '${cmd.id}' not found`);
        ent.transform = JSON.parse(JSON.stringify(cmd.transform));
      } else if (cmd.op === 'set_component') {
        const ent = next.entities.find((e) => e.id === cmd.id);
        if (!ent) throw new Error(`entity '${cmd.id}' not found`);
        ent.components[cmd.key] = JSON.parse(JSON.stringify(cmd.component));
      } else if (cmd.op === 'set_entity_enabled') {
        const ent = next.entities.find((e) => e.id === cmd.id);
        if (!ent) throw new Error(`entity '${cmd.id}' not found`);
        ent.enabled = Boolean(cmd.enabled);
      } else {
        throw new Error(`unsupported EditorCommand op: ${cmd.op}`);
      }
      next.entities.sort((a, b) => (a.id < b.id ? -1 : a.id > b.id ? 1 : 0));
      state.undoStack.push(prev);
      if (state.undoStack.length > 256) state.undoStack.shift();
      state.redoStack.length = 0;
      state.scene = next;
      state.revision += 1;
      syncHudSlots(0);
      return state.revision;
    }

    async function dispatchCommand(cmd) {
      if (rpcCall) {
        await rpcCall('/api/svc/engine/owo_engine_scene_mutate', { command: cmd });
      }
      return applyLocalCommand(cmd);
    }

    async function undo() {
      if (state.undoStack.length === 0) return false;
      if (rpcCall) {
        await rpcCall('/api/svc/engine/owo_engine_scene_mutate', { undo: true });
      }
      state.redoStack.push(JSON.stringify(state.scene));
      state.scene = JSON.parse(state.undoStack.pop());
      state.revision += 1;
      syncHudSlots(0);
      return true;
    }

    async function redo() {
      if (state.redoStack.length === 0) return false;
      if (rpcCall) {
        await rpcCall('/api/svc/engine/owo_engine_scene_mutate', { redo: true });
      }
      state.undoStack.push(JSON.stringify(state.scene));
      state.scene = JSON.parse(state.redoStack.pop());
      state.revision += 1;
      syncHudSlots(0);
      return true;
    }

    function applyConcurrentMcpSnapshot(snapshot) {
      if (!snapshot || typeof snapshot !== 'object') return false;
      const incomingRev = Math.trunc(Number(snapshot.revision) || 0);
      if (incomingRev < state.revision) return false;
      if (Array.isArray(snapshot.entities)) {
        state.scene.entities = JSON.parse(JSON.stringify(snapshot.entities)).sort((a, b) =>
          a.id < b.id ? -1 : a.id > b.id ? 1 : 0
        );
      }
      state.revision = incomingRev;
      if (
        state.selectedEntityId &&
        !state.scene.entities.some((e) => e.id === state.selectedEntityId)
      ) {
        state.selectedEntityId = state.scene.entities[0] ? state.scene.entities[0].id : null;
      }
      syncHudSlots(0);
      return true;
    }

    function applyStageRect(snap) {
      if (!snap || typeof snap !== 'object') return false;
      const seq = Math.trunc(Number(snap.seq) || 0);
      if (state.stageRect.seq !== 0 && seq <= state.stageRect.seq) return false;
      state.stageRect = {
        seq,
        x_px: Math.trunc(Number(snap.x_px) || 0),
        y_px: Math.trunc(Number(snap.y_px) || 0),
        width_px: clampInt(snap.width_px, 1, 16384),
        height_px: clampInt(snap.height_px, 1, 16384),
        backing_scale_milli: clampInt(snap.backing_scale_milli || 2000, 1000, 4000),
        visible: Boolean(snap.visible),
        mux_frontmost: Boolean(snap.mux_frontmost),
      };
      syncHudSlots(state.hud[9]);
      return true;
    }

    function syncHudSlots(frameUs) {
      const enabledCount = state.scene.entities.filter((e) => e.enabled).length;
      state.hud[0] = HUD_SCHEMA_VERSION;
      state.hud[3] = state.scene.entities.length;
      state.hud[4] = enabledCount;
      state.hud[5] = state.revision & 0xffffffff;
      state.hud[7] = state.viewportPath === 'docked_metal_stage' ? 120 : 60;
      const budget = state.viewportPath === 'docked_metal_stage'
        ? FRAME_BUDGET_120HZ_US
        : FRAME_BUDGET_60HZ_US;
      state.hud[15] = budget;
      if (frameUs > 0) {
        state.hud[1] = (state.hud[1] + 1) | 0;
        state.hud[9] = clampInt(frameUs, 0, 0x7fffffff);
        if (state.hud[9] > state.hud[10]) state.hud[10] = state.hud[9];
        if (state.hud[9] > budget) state.hud[11] = (state.hud[11] + 1) | 0;
      }
      state.hud[12] = Math.trunc((state.stageRect.width_px * state.stageRect.backing_scale_milli) / 1000);
      state.hud[13] = Math.trunc((state.stageRect.height_px * state.stageRect.backing_scale_milli) / 1000);
      state.hud[14] = state.stageRect.backing_scale_milli;
      let flags = 0;
      if (state.viewportPath === 'docked_metal_stage') flags |= (1 << 7) | (1 << 8);
      if (state.stageRect.visible) flags |= (1 << 9);
      if (state.hud[9] > budget) flags |= (1 << 10);
      state.hud[8] = flags;
    }

    syncHudSlots(0);

    return {
      state,
      dispatchCommand,
      undo,
      redo,
      applyConcurrentMcpSnapshot,
      applyStageRect,
      syncHudSlots,
      selectedEntity() {
        return state.scene.entities.find((e) => e.id === state.selectedEntityId) || null;
      },
    };
  }

  return Object.freeze({
    FIXED_SCALE,
    MAX_LOCAL_COORD_BITS,
    DEFAULT_TRANSLATE_SNAP_BITS,
    DEFAULT_ROTATE_SNAP_BAM,
    DEFAULT_SCALE_SNAP_BITS,
    MIN_GIZMO_SCALE_BITS,
    MAX_GIZMO_SCALE_BITS,
    FRAME_BUDGET_60HZ_US,
    FRAME_BUDGET_120HZ_US,
    HUD_SLOT_COUNT,
    HUD_SCHEMA_VERSION,
    OWO_THEMES,
    MODULAR_KIT,
    snapBigInt,
    snapBam,
    isSafeRelativeAssetPath,
    isValidIdentifier,
    raycastPickScene,
    quantizeGizmoDrag,
    generatePalette256,
    inspectEntity,
    buildInspectorCommand,
    createDefaultScene,
    createEditorSession,
  });
});
