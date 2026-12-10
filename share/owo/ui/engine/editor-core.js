/* OwO Engine Option C Hybrid MVP Editor Core (Strict-CSP, pure DOM/integer logic).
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
  const MAX_ACTIVITY_FEED = 256;
  const MAX_APPROVAL_CARDS = 128;
  const MAX_SCRUBBER_TICKS = 100000;
  const VALID_ACTION_RE = /^[a-z][a-z0-9_]{0,63}$/;
  const VALID_VEC3_AXES = new Set(['x_bits', 'y_bits', 'z_bits']);
  const RESERVED_KEYS = new Set(['__proto__', 'constructor', 'prototype']);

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

  function parseStrictBigInt(v, label) {
    if (typeof v === 'bigint') return v;
    if (typeof v === 'number') {
      if (!Number.isInteger(v)) throw new Error(`${label} must be an integer`);
      return BigInt(v);
    }
    if (typeof v === 'string' && /^-?\d+$/.test(v.trim())) {
      return BigInt(v.trim());
    }
    throw new Error(`${label} must be a base-10 integer`);
  }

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
    return (
      typeof id === 'string' &&
      !RESERVED_KEYS.has(id) &&
      /^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$/.test(id)
    );
  }

  function scaledHalfExtent(baseBits, scaleBits) {
    const base = BigInt(Math.abs(Math.trunc(Number(baseBits) || 0)));
    const scale = BigInt(Math.abs(Math.trunc(Number(scaleBits) || 0)));
    const prod = (base * scale) >> 16n;
    if (prod <= 0n) return FIXED_SCALE;
    return prod > MAX_LOCAL_COORD_BITS ? MAX_LOCAL_COORD_BITS : prod;
  }

  function entityAabb(entity) {
    const compObj = (entity && entity.components) || {};
    const sortedKeys = Object.keys(compObj).sort();
    let volume = null;
    for (const k of sortedKeys) {
      const c = compObj[k];
      if (c && (c.kind === 'collider' || c.kind === 'trigger')) {
        volume = c;
        break;
      }
    }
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
    let tMax = (1n << 63n) - 1n;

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

    const posX = toBigIntSafe(entity.transform.position.x_bits);
    const posY = toBigIntSafe(entity.transform.position.y_bits);
    const posZ = toBigIntSafe(entity.transform.position.z_bits);

    const next = {
      yaw_bam: (entity.transform.yaw_bam >>> 0),
      position: {
        x_bits: Number(clampBigInt(posX, -MAX_LOCAL_COORD_BITS, MAX_LOCAL_COORD_BITS)),
        y_bits: Number(clampBigInt(posY, -MAX_LOCAL_COORD_BITS, MAX_LOCAL_COORD_BITS)),
        z_bits: Number(clampBigInt(posZ, -MAX_LOCAL_COORD_BITS, MAX_LOCAL_COORD_BITS)),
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
        const raw = posX + toBigIntSafe(d.x_bits);
        next.position.x_bits = Number(clampBigInt(snapBigInt(raw, step), -limX, limX));
      }
      if (my) {
        const raw = posY + toBigIntSafe(d.y_bits);
        next.position.y_bits = Number(clampBigInt(snapBigInt(raw, step), -limY, limY));
      }
      if (mz) {
        const raw = posZ + toBigIntSafe(d.z_bits);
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

    const compObj = entity.components || {};
    for (const key of Object.keys(compObj).sort()) {
      const comp = compObj[key];
      if (!comp) continue;
      if (comp.kind === 'mesh_ref') {
        fields.push(
          { path: `components.${key}.asset_path`, label: `${key}: Mesh Asset`, schemaType: 'ComponentIr::MeshRef.asset_path', kind: 'asset_path', readOnly: false, value: comp.asset_path },
          { path: `components.${key}.palette_index`, label: `${key}: Palette Index`, schemaType: 'ComponentIr::MeshRef.palette_index', kind: 'int', readOnly: false, min: 0, max: 255, value: comp.palette_index },
          { path: `components.${key}.cast_shadow`, label: `${key}: Cast Shadow`, schemaType: 'ComponentIr::MeshRef.cast_shadow', kind: 'bool', readOnly: false, value: Boolean(comp.cast_shadow) }
        );
      } else if (comp.kind === 'script_ref') {
        fields.push(
          { path: `components.${key}.script_path`, label: `${key}: Rhai Script`, schemaType: 'ComponentIr::ScriptRef.script_path', kind: 'asset_path', readOnly: false, value: comp.script_path },
          { path: `components.${key}.entry_hook`, label: `${key}: Entry Hook`, schemaType: 'ComponentIr::ScriptRef.entry_hook', kind: 'text', readOnly: false, value: comp.entry_hook }
        );
      } else if (comp.kind === 'collider') {
        fields.push(
          { path: `components.${key}.is_static`, label: `${key}: Static Collider`, schemaType: 'ComponentIr::Collider.is_static', kind: 'bool', readOnly: false, value: Boolean(comp.is_static) },
          { path: `components.${key}.surface_tag`, label: `${key}: Surface Tag`, schemaType: 'ComponentIr::Collider.surface_tag', kind: 'int', readOnly: false, min: 0, max: 65535, value: comp.surface_tag }
        );
      } else if (comp.kind === 'trigger') {
        fields.push(
          { path: `components.${key}.event_name`, label: `${key}: Trigger Event`, schemaType: 'ComponentIr::Trigger.event_name', kind: 'text', readOnly: false, value: comp.event_name }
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
        const n = parseStrictBigInt(rawValue, 'yaw_bam');
        if (n < 0n || n > 0xffffffffn) {
          throw new Error('yaw_bam out of u32 bounds');
        }
        next.yaw_bam = Number(n) >>> 0;
      } else if (path.startsWith('transform.position.')) {
        const parts = path.split('.');
        const axis = parts[2];
        if (parts.length !== 3 || !VALID_VEC3_AXES.has(axis)) {
          throw new Error(`invalid position axis: ${axis}`);
        }
        const bits = parseStrictBigInt(rawValue, `position.${axis}`);
        if (bits < -MAX_LOCAL_COORD_BITS || bits > MAX_LOCAL_COORD_BITS) {
          throw new Error(`position ${axis} exceeds |coord| <= 16384`);
        }
        next.position[axis] = Number(bits);
      } else if (path.startsWith('transform.scale.')) {
        const parts = path.split('.');
        const axis = parts[2];
        if (parts.length !== 3 || !VALID_VEC3_AXES.has(axis)) {
          throw new Error(`invalid scale axis: ${axis}`);
        }
        const bits = parseStrictBigInt(rawValue, `scale.${axis}`);
        next.scale[axis] = Number(
          clampBigInt(bits, BigInt(MIN_GIZMO_SCALE_BITS), BigInt(MAX_GIZMO_SCALE_BITS))
        );
      } else {
        throw new Error(`unknown transform field: ${path}`);
      }
      return { op: 'set_transform', id: entity.id, transform: next };
    }
    if (path.startsWith('components.')) {
      const parts = path.split('.');
      const key = parts[1];
      const prop = parts[2];
      if (!isValidIdentifier(key) || !entity.components || !Object.prototype.hasOwnProperty.call(entity.components, key)) {
        throw new Error(`component '${key}' not found`);
      }
      const nextComp = JSON.parse(JSON.stringify(entity.components[key]));
      if (prop === 'asset_path' || prop === 'script_path') {
        if (!isSafeRelativeAssetPath(String(rawValue))) {
          throw new Error('asset path failed relative path guard');
        }
        nextComp[prop] = String(rawValue);
      } else if (prop === 'palette_index') {
        const idx = parseStrictBigInt(rawValue, 'palette_index');
        if (idx < 0n || idx > 255n) {
          throw new Error('palette_index must be in 0..=255');
        }
        nextComp.palette_index = Number(idx);
      } else if (prop === 'surface_tag') {
        const tag = parseStrictBigInt(rawValue, 'surface_tag');
        if (tag < 0n || tag > 65535n) {
          throw new Error('surface_tag must be in 0..=65535');
        }
        nextComp.surface_tag = Number(tag);
      } else if (prop === 'cast_shadow' || prop === 'is_static') {
        nextComp[prop] = Boolean(rawValue);
      } else if (prop === 'entry_hook' || prop === 'event_name') {
        if (!isValidIdentifier(String(rawValue))) {
          throw new Error(`${prop} must be a valid identifier`);
        }
        nextComp[prop] = String(rawValue);
      } else if (prop === 'value') {
        nextComp.value = String(rawValue).slice(0, 128);
      } else {
        throw new Error(`unsupported component property: ${prop}`);
      }
      return { op: 'set_component', id: entity.id, key, component: nextComp };
    }
    throw new Error(`unsupported inspector path: ${path}`);
  }

  function computeSceneDigestWord(scene) {
    const text = JSON.stringify(scene);
    let h = 0x811c9dc5;
    for (let i = 0; i < text.length; i += 1) {
      h ^= text.charCodeAt(i);
      h = Math.imul(h, 0x01000193) >>> 0;
    }
    return h | 0;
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

  function applyCommandToScene(next, cmd, depth) {
    if (depth > 32) throw new Error('batch depth exceeded');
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
      if (!isValidIdentifier(cmd.key)) throw new Error(`invalid component key '${cmd.key}'`);
      const ent = next.entities.find((e) => e.id === cmd.id);
      if (!ent) throw new Error(`entity '${cmd.id}' not found`);
      ent.components[cmd.key] = JSON.parse(JSON.stringify(cmd.component));
    } else if (cmd.op === 'remove_component') {
      if (!isValidIdentifier(cmd.key)) throw new Error(`invalid component key '${cmd.key}'`);
      const ent = next.entities.find((e) => e.id === cmd.id);
      if (!ent || !Object.prototype.hasOwnProperty.call(ent.components, cmd.key)) {
        throw new Error(`component '${cmd.key}' not found`);
      }
      delete ent.components[cmd.key];
    } else if (cmd.op === 'set_entity_enabled') {
      const ent = next.entities.find((e) => e.id === cmd.id);
      if (!ent) throw new Error(`entity '${cmd.id}' not found`);
      ent.enabled = Boolean(cmd.enabled);
    } else if (cmd.op === 'set_scene_meta') {
      if (typeof cmd.name === 'string') next.name = cmd.name;
      if (cmd.world_seed !== undefined && cmd.world_seed !== null) {
        next.world_seed = Number(parseStrictBigInt(cmd.world_seed, 'world_seed'));
      }
    } else if (cmd.op === 'batch') {
      if (!Array.isArray(cmd.commands) || cmd.commands.length === 0) {
        throw new Error('batch command must be non-empty');
      }
      for (const sub of cmd.commands) {
        applyCommandToScene(next, sub, depth + 1);
      }
    } else {
      throw new Error(`unsupported EditorCommand op: ${cmd.op}`);
    }
  }

  function computeHashHex(text) {
    // Deterministic 256-bit integer digest (8 x 32-bit FNV-1a lanes with distinct seeds).
    const seeds = [
      0x811c9dc5, 0x9e3779b9, 0x85ebca6b, 0xc2b2ae35,
      0x27d4eb2f, 0x165667b1, 0xd3a2646c, 0xfd7046c5,
    ];
    let out = '';
    for (let lane = 0; lane < 8; lane += 1) {
      let h = seeds[lane] >>> 0;
      for (let i = 0; i < text.length; i += 1) {
        h ^= (text.charCodeAt(i) + lane * 31) & 0xff;
        h = Math.imul(h, 0x01000193) >>> 0;
      }
      out += (h >>> 0).toString(16).padStart(8, '0');
    }
    return out;
  }

  function computeSceneHashHex(scene) {
    return computeHashHex(JSON.stringify(scene));
  }

  function chainStepHash(prevChainHex, tick, stateHashHex) {
    return computeHashHex(`${prevChainHex}|${tick}|${stateHashHex}`);
  }

  function isStaticEntity(entity) {
    const comps = (entity && entity.components) || {};
    for (const key of Object.keys(comps)) {
      const c = comps[key];
      if (c && c.kind === 'collider' && c.is_static) return true;
    }
    return false;
  }

  function stepSceneDeterministic(scene, input) {
    const next = JSON.parse(JSON.stringify(scene));
    const dx = toBigIntSafe(input && input.move_x !== undefined ? input.move_x : 0);
    const dz = toBigIntSafe(input && input.move_z !== undefined ? input.move_z : 0);
    if (dx !== 0n || dz !== 0n) {
      for (const ent of next.entities) {
        if (!ent.enabled || isStaticEntity(ent)) continue;
        const px = toBigIntSafe(ent.transform.position.x_bits) + dx;
        const pz = toBigIntSafe(ent.transform.position.z_bits) + dz;
        ent.transform.position.x_bits = Number(
          clampBigInt(px, -MAX_LOCAL_COORD_BITS, MAX_LOCAL_COORD_BITS)
        );
        ent.transform.position.z_bits = Number(
          clampBigInt(pz, -MAX_LOCAL_COORD_BITS, MAX_LOCAL_COORD_BITS)
        );
      }
    }
    return next;
  }

  function ceilLog2Int(n) {
    if (n <= 1) return 0;
    let v = n - 1;
    let bits = 0;
    while (v > 0) {
      v = Math.floor(v / 2);
      bits += 1;
    }
    return bits;
  }

  function diffScenes(expectedScene, actualScene) {
    const diffs = [];
    const len = Math.max(expectedScene.entities.length, actualScene.entities.length);
    for (let i = 0; i < len; i += 1) {
      const a = expectedScene.entities[i];
      const b = actualScene.entities[i];
      if (!a || !b) {
        diffs.push({
          system: 'entities',
          field: 'presence',
          expected: a ? a.id : 'missing',
          actual: b ? b.id : 'missing',
        });
        continue;
      }
      for (const axis of ['x_bits', 'y_bits', 'z_bits']) {
        if (a.transform.position[axis] !== b.transform.position[axis]) {
          diffs.push({
            system: 'transform',
            field: `${a.id}.position.${axis}`,
            expected: String(a.transform.position[axis]),
            actual: String(b.transform.position[axis]),
          });
        }
      }
      if ((a.transform.yaw_bam >>> 0) !== (b.transform.yaw_bam >>> 0)) {
        diffs.push({
          system: 'transform',
          field: `${a.id}.yaw_bam`,
          expected: String(a.transform.yaw_bam >>> 0),
          actual: String(b.transform.yaw_bam >>> 0),
        });
      }
    }
    return diffs;
  }

  function createPieController(getScene, applyScene, options) {
    const cap = clampInt((options && options.snapshotCapacity) || 1024, 1, 4096);
    const pie = {
      mode: 'stopped',
      tick: 0,
      prePlayJson: null,
      prePlayHash: null,
      currentScene: null,
      currentHash: null,
      chainHash: null,
      snapshots: [],
      inputs: [],
      lastRestoreReport: null,
    };

    function pushSnap(tick, sceneJson, stateHash, chainHash) {
      if (pie.snapshots.length >= cap) pie.snapshots.shift();
      pie.snapshots.push({ tick, sceneJson, stateHash, chainHash });
    }

    function startPlay() {
      if (pie.mode !== 'stopped') throw new Error('PIE session already active');
      const snapJson = JSON.stringify(getScene());
      const stateHash = computeHashHex(snapJson);
      const chainHash = chainStepHash('0'.repeat(64), 0, stateHash);
      pie.mode = 'playing';
      pie.tick = 0;
      pie.prePlayJson = snapJson;
      pie.prePlayHash = stateHash;
      pie.currentScene = JSON.parse(snapJson);
      pie.currentHash = stateHash;
      pie.chainHash = chainHash;
      pie.snapshots = [];
      pie.inputs = [];
      pushSnap(0, snapJson, stateHash, chainHash);
      return {
        mode: pie.mode,
        tick: 0,
        pre_play_hash: stateHash,
      };
    }

    function pause() {
      if (pie.mode === 'stopped') throw new Error('PIE session not active');
      pie.mode = 'paused';
      return pie.mode;
    }

    function resume() {
      if (pie.mode === 'stopped') throw new Error('PIE session not active');
      pie.mode = 'playing';
      return pie.mode;
    }

    function stepForward(input) {
      if (pie.mode === 'stopped') throw new Error('PIE session not active');
      if (pie.inputs.length >= MAX_SCRUBBER_TICKS) {
        throw new Error(`PIE timeline exceeds ${MAX_SCRUBBER_TICKS} ticks`);
      }
      const normalized = {
        move_x: Math.trunc(Number(input && input.move_x) || 0),
        move_z: Math.trunc(Number(input && input.move_z) || 0),
        buttons: (Math.trunc(Number(input && input.buttons) || 0) >>> 0),
      };
      const nextScene = stepSceneDeterministic(pie.currentScene, normalized);
      const nextJson = JSON.stringify(nextScene);
      const nextTick = pie.tick + 1;
      const nextHash = computeHashHex(nextJson);
      const nextChain = chainStepHash(pie.chainHash, nextTick, nextHash);
      pie.tick = nextTick;
      pie.currentScene = nextScene;
      pie.currentHash = nextHash;
      pie.chainHash = nextChain;
      pie.inputs.push(normalized);
      pushSnap(nextTick, nextJson, nextHash, nextChain);
      if (typeof applyScene === 'function') applyScene(JSON.parse(nextJson));
      return { tick: nextTick, state_hash: nextHash, chain_hash: nextChain };
    }

    function stepBackward() {
      if (pie.mode === 'stopped') throw new Error('PIE session not active');
      if (pie.tick === 0) throw new Error('cannot step backward before tick 0');
      const target = pie.tick - 1;
      let snap = null;
      if (target === 0) {
        snap = {
          tick: 0,
          sceneJson: pie.prePlayJson,
          stateHash: pie.prePlayHash,
          chainHash: chainStepHash('0'.repeat(64), 0, pie.prePlayHash),
        };
      } else {
        snap = pie.snapshots.find((s) => s.tick === target) || null;
      }
      if (!snap) throw new Error(`snapshot for tick ${target} evicted`);
      pie.tick = target;
      pie.currentScene = JSON.parse(snap.sceneJson);
      pie.currentHash = snap.stateHash;
      pie.chainHash = snap.chainHash;
      pie.snapshots = pie.snapshots.filter((s) => s.tick <= target);
      pie.inputs.length = target;
      pie.mode = 'paused';
      if (typeof applyScene === 'function') applyScene(JSON.parse(snap.sceneJson));
      return { tick: target, state_hash: snap.stateHash, chain_hash: snap.chainHash };
    }

    function stopAndRestore() {
      if (pie.mode === 'stopped') throw new Error('PIE session not active');
      const ticksElapsed = pie.tick;
      const restoredScene = JSON.parse(pie.prePlayJson);
      const restoredHash = computeSceneHashHex(restoredScene);
      pie.mode = 'stopped';
      pie.tick = 0;
      pie.currentScene = restoredScene;
      pie.currentHash = restoredHash;
      pie.chainHash = chainStepHash('0'.repeat(64), 0, restoredHash);
      pie.snapshots = [];
      pie.inputs = [];
      if (typeof applyScene === 'function') applyScene(restoredScene);
      const report = {
        restored_tick: 0,
        pre_play_hash: pie.prePlayHash,
        restored_hash: restoredHash,
        exact_match: restoredHash === pie.prePlayHash,
        ticks_elapsed_before_stop: ticksElapsed,
      };
      pie.lastRestoreReport = report;
      return report;
    }

    return {
      state: pie,
      startPlay,
      pause,
      resume,
      stepForward,
      stepBackward,
      stopAndRestore,
    };
  }

  function createReplayScrubber(baseScene, initialInputs, options) {
    const cap = clampInt((options && options.snapshotCapacity) || 256, 1, 4096);
    const inputs = Array.isArray(initialInputs)
      ? initialInputs.map((inp) => ({
          move_x: Math.trunc(Number(inp && inp.move_x) || 0),
          move_z: Math.trunc(Number(inp && inp.move_z) || 0),
          buttons: (Math.trunc(Number(inp && inp.buttons) || 0) >>> 0),
        }))
      : [];
    if (inputs.length > MAX_SCRUBBER_TICKS) {
      throw new Error(`timeline exceeds ${MAX_SCRUBBER_TICKS} ticks`);
    }
    const baseJson = JSON.stringify(baseScene);
    const baseHash = computeHashHex(baseJson);
    const baseChain = chainStepHash('0'.repeat(64), 0, baseHash);

    const state = {
      cursorTick: 0,
      totalTicks: inputs.length,
      currentScene: JSON.parse(baseJson),
      stateHash: baseHash,
      chainHash: baseChain,
      inputs,
      snapshots: [],
    };

    function pushSnap(tick, sceneJson, stateHash, chainHash) {
      if (state.snapshots.length >= cap) state.snapshots.shift();
      state.snapshots.push({ tick, sceneJson, stateHash, chainHash });
    }

    function simulateAll() {
      state.snapshots = [];
      let cur = JSON.parse(baseJson);
      let h = baseHash;
      let c = baseChain;
      pushSnap(0, baseJson, h, c);
      for (let i = 0; i < state.inputs.length; i += 1) {
        cur = stepSceneDeterministic(cur, state.inputs[i]);
        const j = JSON.stringify(cur);
        h = computeHashHex(j);
        c = chainStepHash(c, i + 1, h);
        pushSnap(i + 1, j, h, c);
      }
      state.cursorTick = state.inputs.length;
      state.totalTicks = state.inputs.length;
      state.currentScene = cur;
      state.stateHash = h;
      state.chainHash = c;
      state.finalStateHash = h;
      state.finalChainHash = c;
    }

    simulateAll();

    function seek(targetTick) {
      const target = Math.trunc(Number(targetTick));
      if (!Number.isInteger(target) || target < 0 || target > state.totalTicks) {
        throw new Error(`seek tick ${targetTick} out of range 0..=${state.totalTicks}`);
      }
      const exact = state.snapshots.find((s) => s.tick === target);
      if (exact) {
        state.cursorTick = target;
        state.currentScene = JSON.parse(exact.sceneJson);
        state.stateHash = exact.stateHash;
        state.chainHash = exact.chainHash;
        return {
          tick: target,
          total_ticks: state.totalTicks,
          state_hash: exact.stateHash,
          chain_hash: exact.chainHash,
          ticks_replayed: 0,
        };
      }

      let nearest = null;
      for (const s of state.snapshots) {
        if (s.tick <= target && (!nearest || s.tick > nearest.tick)) nearest = s;
      }
      let tick = nearest ? nearest.tick : 0;
      let cur = JSON.parse(nearest ? nearest.sceneJson : baseJson);
      let h = nearest ? nearest.stateHash : baseHash;
      let c = nearest ? nearest.chainHash : baseChain;
      let replayed = 0;
      while (tick < target) {
        cur = stepSceneDeterministic(cur, state.inputs[tick]);
        tick += 1;
        h = computeSceneHashHex(cur);
        c = chainStepHash(c, tick, h);
        replayed += 1;
      }
      state.cursorTick = tick;
      state.currentScene = cur;
      state.stateHash = h;
      state.chainHash = c;
      return {
        tick,
        total_ticks: state.totalTicks,
        state_hash: h,
        chain_hash: c,
        ticks_replayed: replayed,
      };
    }

    function editInputAndResimulate(tickIndex, replacement) {
      const idx = Math.trunc(Number(tickIndex));
      if (!Number.isInteger(idx) || idx < 0 || idx >= state.totalTicks) {
        throw new Error(`edit tick_index ${tickIndex} out of range 0..${state.totalTicks}`);
      }
      state.inputs[idx] = {
        move_x: Math.trunc(Number(replacement && replacement.move_x) || 0),
        move_z: Math.trunc(Number(replacement && replacement.move_z) || 0),
        buttons: (Math.trunc(Number(replacement && replacement.buttons) || 0) >>> 0),
      };
      simulateAll();
      return {
        edited_tick_index: idx,
        total_ticks: state.totalTicks,
        final_state_hash: state.stateHash,
        final_chain_hash: state.chainHash,
      };
    }

    function verifyHeadlessParity() {
      let cur = JSON.parse(baseJson);
      let h = baseHash;
      let c = baseChain;
      let cursorH = state.cursorTick === 0 ? h : null;
      let cursorC = state.cursorTick === 0 ? c : null;
      for (let i = 0; i < state.inputs.length; i += 1) {
        cur = stepSceneDeterministic(cur, state.inputs[i]);
        h = computeSceneHashHex(cur);
        c = chainStepHash(c, i + 1, h);
        if (i + 1 === state.cursorTick) {
          cursorH = h;
          cursorC = c;
        }
      }
      const finalMatches = h === state.finalStateHash && c === state.finalChainHash;
      const cursorMatches = cursorH === state.stateHash && cursorC === state.chainHash;
      return {
        ticks_verified: state.inputs.length,
        final_state_hash: h,
        final_chain_hash: c,
        matches: finalMatches && cursorMatches,
      };
    }

    function runBisect(corruptTick) {
      const total = state.totalTicks;
      const maxProbes = ceilLog2Int(total) + 1;
      const fault =
        corruptTick !== undefined && corruptTick !== null ? Math.trunc(Number(corruptTick)) : null;

      function runTo(targetTick, withFault) {
        let cur = JSON.parse(baseJson);
        let h = baseHash;
        let c = baseChain;
        for (let i = 0; i < targetTick; i += 1) {
          cur = stepSceneDeterministic(cur, state.inputs[i]);
          const t = i + 1;
          if (withFault && fault !== null && t === fault && cur.entities[0]) {
            cur.entities[0].transform.position.x_bits += 1;
          }
          h = computeSceneHashHex(cur);
          c = chainStepHash(c, t, h);
        }
        return { scene: cur, stateHash: h, chainHash: c };
      }

      if (total === 0) {
        return { total_ticks: 0, probes: 0, max_probes: 1, diverged: false, divergent_tick: null, diffs: [] };
      }

      let probes = 1;
      const endRef = runTo(total, false);
      const endCand = runTo(total, true);
      if (endRef.chainHash === endCand.chainHash) {
        return {
          total_ticks: total,
          probes,
          max_probes: maxProbes,
          diverged: false,
          divergent_tick: null,
          diffs: [],
        };
      }

      let lo = 1;
      let hi = total;
      let bestRef = endRef;
      let bestCand = endCand;
      while (lo < hi) {
        const mid = Math.floor((lo + hi) / 2);
        probes += 1;
        const r = runTo(mid, false);
        const c = runTo(mid, true);
        if (r.chainHash !== c.chainHash) {
          hi = mid;
          bestRef = r;
          bestCand = c;
        } else {
          lo = mid + 1;
        }
      }

      return {
        total_ticks: total,
        probes,
        max_probes: maxProbes,
        diverged: true,
        divergent_tick: lo,
        expected_state_hash: bestRef.stateHash,
        actual_state_hash: bestCand.stateHash,
        expected_chain_hash: bestRef.chainHash,
        actual_chain_hash: bestCand.chainHash,
        diffs: diffScenes(bestRef.scene, bestCand.scene),
      };
    }

    return {
      state,
      seek,
      editInputAndResimulate,
      verifyHeadlessParity,
      runBisect,
    };
  }

  function createApprovalQueue() {
    let nextSeq = 0;
    const byId = new Map();
    const order = [];

    function stage(action, summary, diffLines, argsCanonical, daemonApprovalId) {
      if (typeof action !== 'string' || !VALID_ACTION_RE.test(action)) {
        throw new Error(`invalid engine approval action: ${String(action)}`);
      }
      nextSeq += 1;
      const argsDigest = computeHashHex(`${action}\0${String(argsCanonical || '{}')}`);
      const approvalId =
        typeof daemonApprovalId === 'string' && daemonApprovalId.length > 0
          ? daemonApprovalId
          : `apr_${nextSeq.toString(16).padStart(16, '0')}${argsDigest.slice(0, 16)}`;
      const card = {
        approval_id: approvalId,
        action,
        scope: `services.engine.${action}`,
        summary: String(summary || `Approve owo_engine_${action}`),
        diff_lines: Array.isArray(diffLines) ? diffLines.slice() : [],
        args_digest: argsDigest,
        danger: action === 'config_write',
        status: 'pending',
      };
      if (byId.has(approvalId)) {
        const existingIdx = order.indexOf(approvalId);
        if (existingIdx !== -1) order.splice(existingIdx, 1);
      }
      byId.set(approvalId, card);
      order.push(approvalId);
      while (order.length > MAX_APPROVAL_CARDS) {
        const oldest = order.shift();
        byId.delete(oldest);
      }
      return Object.assign({}, card);
    }

    function approve(approvalId) {
      const card = byId.get(approvalId);
      if (!card) throw new Error(`unknown approval card: ${approvalId}`);
      if (card.status !== 'pending') {
        throw new Error(`cannot approve card in status ${card.status}`);
      }
      card.status = 'approved';
      return Object.assign({}, card);
    }

    function deny(approvalId) {
      const card = byId.get(approvalId);
      if (!card) throw new Error(`unknown approval card: ${approvalId}`);
      if (card.status !== 'pending') {
        throw new Error(`cannot deny card in status ${card.status}`);
      }
      card.status = 'denied';
      return Object.assign({}, card);
    }

    function consume(approvalId, expectedAction) {
      const card = byId.get(approvalId);
      if (!card) throw new Error(`unknown approval card: ${approvalId}`);
      if (card.action !== expectedAction) {
        throw new Error(`approval action mismatch: expected ${expectedAction}, got ${card.action}`);
      }
      if (card.status !== 'approved') {
        throw new Error(`cannot consume card in status ${card.status}`);
      }
      card.status = 'consumed';
      return Object.assign({}, card);
    }

    return {
      stage,
      approve,
      deny,
      consume,
      get(approvalId) {
        const card = byId.get(approvalId);
        return card ? Object.assign({}, card) : null;
      },
      cards() {
        return order.map((id) => Object.assign({}, byId.get(id)));
      },
      pendingCount() {
        let n = 0;
        for (const c of byId.values()) {
          if (c.status === 'pending') n += 1;
        }
        return n;
      },
    };
  }

  function primaryEntityIdFromCommand(cmd) {
    if (!cmd || typeof cmd !== 'object') return null;
    if (cmd.op === 'spawn_entity' && cmd.entity) return cmd.entity.id || null;
    if (typeof cmd.id === 'string') return cmd.id;
    if (cmd.op === 'batch' && Array.isArray(cmd.commands)) {
      for (const sub of cmd.commands) {
        const id = primaryEntityIdFromCommand(sub);
        if (id) return id;
      }
    }
    return null;
  }

  function createEditorSession(options) {
    const opts = options || {};
    const rpcCall = typeof opts.rpcCall === 'function' ? opts.rpcCall : null;
    const hudBuffer = new Int32Array(HUD_SLOT_COUNT);
    hudBuffer[0] = HUD_SCHEMA_VERSION;
    hudBuffer[7] = 120;
    hudBuffer[15] = FRAME_BUDGET_120HZ_US;

    let tickCount64 = 0n;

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
      mirror: {
        owner: { owner: 'human' },
        agentSelectedEntityId: null,
        agentCamera: {
          entity_id: null,
          position_bits: [0, 0, 0],
          yaw_bam: 0,
        },
        lastInput: { buttons: 0, move_x: 0, move_z: 0 },
        playTick: 0,
        playStateHash: '0'.repeat(64),
        commandSeq: 0,
        activityFeed: [],
      },
    };

    function recordMirrorActivity(actor, kind, summary, entityId) {
      state.mirror.commandSeq += 1;
      state.mirror.activityFeed.push({
        seq: state.mirror.commandSeq,
        actor,
        kind,
        summary,
        revision: state.revision,
        tick: state.mirror.playTick,
        entity_id: entityId || null,
      });
      if (state.mirror.activityFeed.length > MAX_ACTIVITY_FEED) {
        state.mirror.activityFeed.shift();
      }
      return state.mirror.commandSeq;
    }

    function refreshAgentSelection(hintedEntityId) {
      const targetId = hintedEntityId || state.mirror.agentSelectedEntityId;
      if (targetId) {
        const ent = state.scene.entities.find((e) => e.id === targetId);
        if (ent) {
          state.mirror.agentSelectedEntityId = ent.id;
          state.mirror.agentCamera = {
            entity_id: ent.id,
            position_bits: [
              ent.transform.position.x_bits,
              ent.transform.position.y_bits,
              ent.transform.position.z_bits,
            ],
            yaw_bam: ent.transform.yaw_bam >>> 0,
          };
          return;
        }
      }
      state.mirror.agentSelectedEntityId = null;
      state.mirror.agentCamera.entity_id = null;
    }

    function applyLocalCommand(cmd, serverRevision) {
      const prev = JSON.stringify(state.scene);
      const next = JSON.parse(prev);
      applyCommandToScene(next, cmd, 0);
      next.entities.sort((a, b) => (a.id < b.id ? -1 : a.id > b.id ? 1 : 0));
      state.undoStack.push(prev);
      if (state.undoStack.length > 256) state.undoStack.shift();
      state.redoStack.length = 0;
      state.scene = next;
      state.revision =
        typeof serverRevision === 'number' && Number.isInteger(serverRevision)
          ? serverRevision
          : state.revision + 1;
      syncHudSlots(0);
      return state.revision;
    }

    async function dispatchCommand(cmd) {
      let resp = null;
      if (rpcCall) {
        resp = await rpcCall('/api/svc/engine/owo_engine_scene_mutate', { command: cmd });
      }
      const rev = applyLocalCommand(cmd, resp && resp.revision);
      refreshAgentSelection(null);
      recordMirrorActivity('human', 'human_edit', cmd.op || 'edit', primaryEntityIdFromCommand(cmd));
      return rev;
    }

    function applyAgentEdit(agentId, cmd, serverRevision) {
      if (!isValidIdentifier(agentId)) throw new Error(`invalid actor id: ${agentId}`);
      const targetId = primaryEntityIdFromCommand(cmd);
      const rev = applyLocalCommand(cmd, serverRevision);
      refreshAgentSelection(targetId);
      recordMirrorActivity(agentId, 'agent_edit', `${cmd.op}:${targetId || 'scene'}`, targetId);
      return rev;
    }

    function releaseToAgent(agentId) {
      if (!isValidIdentifier(agentId)) throw new Error(`invalid actor id: ${agentId}`);
      state.mirror.owner = { owner: 'agent', agent_id: agentId };
      return recordMirrorActivity(
        agentId,
        'agent_resumed',
        `agent_control:${agentId}`,
        state.mirror.agentSelectedEntityId
      );
    }

    function applyAgentPlayTick(agentId, tick, input, stateHash, camera) {
      if (!isValidIdentifier(agentId)) throw new Error(`invalid actor id: ${agentId}`);
      if (state.mirror.owner.owner !== 'agent') {
        throw new Error('human currently owns play control; agent play tick rejected');
      }
      if (state.mirror.owner.agent_id !== agentId) {
        throw new Error(`agent '${state.mirror.owner.agent_id}' owns play control`);
      }
      const nextTick = Math.trunc(Number(tick));
      if (!Number.isInteger(nextTick) || nextTick < state.mirror.playTick) {
        throw new Error(`stale play tick ${tick} (latest ${state.mirror.playTick})`);
      }
      const normalizedInput = {
        buttons: (Math.trunc(Number(input && input.buttons) || 0) >>> 0),
        move_x: clampInt(input && input.move_x, -32767, 32767),
        move_z: clampInt(input && input.move_z, -32767, 32767),
      };
      state.mirror.playTick = nextTick;
      state.mirror.lastInput = normalizedInput;
      if (typeof stateHash === 'string' && stateHash.length > 0) {
        state.mirror.playStateHash = stateHash;
      }
      if (camera && typeof camera === 'object') {
        const validEntity =
          camera.entity_id && state.scene.entities.some((e) => e.id === camera.entity_id)
            ? camera.entity_id
            : null;
        state.mirror.agentSelectedEntityId = validEntity;
        state.mirror.agentCamera = {
          entity_id: validEntity,
          position_bits: Array.isArray(camera.position_bits)
            ? camera.position_bits.slice(0, 3).map((v) => Math.trunc(Number(v) || 0))
            : [0, 0, 0],
          yaw_bam: (Math.trunc(Number(camera.yaw_bam) || 0) >>> 0),
        };
      }
      return recordMirrorActivity(
        agentId,
        'agent_play_tick',
        `tick=${nextTick} btn=0x${normalizedInput.buttons.toString(16)} move=(${normalizedInput.move_x},${normalizedInput.move_z})`,
        state.mirror.agentSelectedEntityId
      );
    }

    function humanTakeover(overrideInput) {
      const previousOwner = Object.assign({}, state.mirror.owner);
      state.mirror.owner = { owner: 'human' };
      const handedOff = overrideInput
        ? {
            buttons: (Math.trunc(Number(overrideInput.buttons) || 0) >>> 0),
            move_x: clampInt(overrideInput.move_x, -32767, 32767),
            move_z: clampInt(overrideInput.move_z, -32767, 32767),
          }
        : Object.assign({}, state.mirror.lastInput);
      state.mirror.lastInput = handedOff;
      const seq = recordMirrorActivity(
        'human',
        'human_takeover',
        `takeover@tick=${state.mirror.playTick} btn=0x${handedOff.buttons.toString(16)} move=(${handedOff.move_x},${handedOff.move_z})`,
        state.mirror.agentSelectedEntityId
      );
      return {
        seq,
        previous_owner: previousOwner,
        handed_off_input: handedOff,
        tick: state.mirror.playTick,
        state_hash: state.mirror.playStateHash,
      };
    }

    function humanAct(tick, input, stateHash) {
      if (state.mirror.owner.owner !== 'human') {
        throw new Error('agent currently owns play control; call humanTakeover first');
      }
      const nextTick = Math.trunc(Number(tick));
      if (!Number.isInteger(nextTick) || nextTick < state.mirror.playTick) {
        throw new Error(`stale play tick ${tick} (latest ${state.mirror.playTick})`);
      }
      const normalizedInput = {
        buttons: (Math.trunc(Number(input && input.buttons) || 0) >>> 0),
        move_x: clampInt(input && input.move_x, -32767, 32767),
        move_z: clampInt(input && input.move_z, -32767, 32767),
      };
      state.mirror.playTick = nextTick;
      state.mirror.lastInput = normalizedInput;
      if (typeof stateHash === 'string' && stateHash.length > 0) {
        state.mirror.playStateHash = stateHash;
      }
      return recordMirrorActivity(
        'human',
        'human_play_tick',
        `human_tick=${nextTick} btn=0x${normalizedInput.buttons.toString(16)} move=(${normalizedInput.move_x},${normalizedInput.move_z})`,
        state.mirror.agentSelectedEntityId
      );
    }

    async function undo() {
      if (state.undoStack.length === 0) return false;
      let resp = null;
      if (rpcCall) {
        resp = await rpcCall('/api/svc/engine/owo_engine_scene_mutate', { undo: true });
      }
      state.redoStack.push(JSON.stringify(state.scene));
      state.scene = JSON.parse(state.undoStack.pop());
      state.revision =
        resp && typeof resp.revision === 'number' ? resp.revision : state.revision + 1;
      refreshAgentSelection(null);
      recordMirrorActivity('human', 'human_undo', `undo@rev=${state.revision}`, state.mirror.agentSelectedEntityId);
      syncHudSlots(0);
      return true;
    }

    async function redo() {
      if (state.redoStack.length === 0) return false;
      let resp = null;
      if (rpcCall) {
        resp = await rpcCall('/api/svc/engine/owo_engine_scene_mutate', { redo: true });
      }
      state.undoStack.push(JSON.stringify(state.scene));
      state.scene = JSON.parse(state.redoStack.pop());
      state.revision =
        resp && typeof resp.revision === 'number' ? resp.revision : state.revision + 1;
      refreshAgentSelection(null);
      recordMirrorActivity('human', 'human_redo', `redo@rev=${state.revision}`, state.mirror.agentSelectedEntityId);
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
        state.undoStack.length = 0;
        state.redoStack.length = 0;
      }
      state.revision = incomingRev;
      if (
        state.selectedEntityId &&
        !state.scene.entities.some((e) => e.id === state.selectedEntityId)
      ) {
        state.selectedEntityId = state.scene.entities[0] ? state.scene.entities[0].id : null;
      }
      refreshAgentSelection(null);
      syncHudSlots(0);
      return true;
    }

    function applyStageRect(snap) {
      if (!snap || typeof snap !== 'object') return false;
      const seq = Math.trunc(Number(snap.seq) || 0);
      if (seq <= 0 || seq <= state.stageRect.seq) return false;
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
      syncHudSlots(0);
      return true;
    }

    function syncHudSlots(frameUs) {
      const enabledCount = state.scene.entities.filter((e) => e.enabled).length;
      state.hud[0] = HUD_SCHEMA_VERSION;
      state.hud[3] = state.scene.entities.length;
      state.hud[4] = enabledCount;
      const rev64 = BigInt(Math.max(0, state.revision));
      state.hud[5] = Number(rev64 & 0xffffffffn) | 0;
      state.hud[6] = Number((rev64 >> 32n) & 0xffffffffn) | 0;
      state.hud[7] = state.viewportPath === 'docked_metal_stage' ? 120 : 60;
      const budget = state.viewportPath === 'docked_metal_stage'
        ? FRAME_BUDGET_120HZ_US
        : FRAME_BUDGET_60HZ_US;
      state.hud[15] = budget;
      if (frameUs > 0) {
        tickCount64 += 1n;
        state.hud[1] = Number(tickCount64 & 0xffffffffn) | 0;
        state.hud[2] = Number((tickCount64 >> 32n) & 0xffffffffn) | 0;
        state.hud[9] = clampInt(frameUs, 0, 0x7fffffff);
        if (state.hud[9] > state.hud[10]) state.hud[10] = state.hud[9];
        if (state.hud[9] > budget && state.hud[11] < 0x7fffffff) {
          state.hud[11] += 1;
        }
      }
      state.hud[12] = Math.trunc((state.stageRect.width_px * state.stageRect.backing_scale_milli) / 1000);
      state.hud[13] = Math.trunc((state.stageRect.height_px * state.stageRect.backing_scale_milli) / 1000);
      state.hud[14] = state.stageRect.backing_scale_milli;
      let flags = 0;
      if (state.viewportPath === 'docked_metal_stage') flags |= (1 << 7) | (1 << 8);
      if (state.stageRect.visible) flags |= (1 << 9);
      if (state.hud[9] > budget) flags |= (1 << 10);
      state.hud[8] = flags;
      state.hud[16] = computeSceneDigestWord(state.scene);
    }

    const pie = createPieController(
      () => state.scene,
      (nextScene) => {
        state.scene = nextScene;
        syncHudSlots(0);
      }
    );
    const approvals = createApprovalQueue();

    syncHudSlots(0);

    return {
      state,
      pie,
      approvals,
      dispatchCommand,
      applyAgentEdit,
      releaseToAgent,
      applyAgentPlayTick,
      humanTakeover,
      humanAct,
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

  function isApprovalRequiredError(err) {
    if (!err) return false;
    const code = err.code || (err.error && err.error.code) || '';
    if (code === 'APPROVAL_REQUIRED' || code === 'ApprovalRequired') return true;
    const msg = typeof err.message === 'string' ? err.message : '';
    return msg.includes('APPROVAL_REQUIRED');
  }

  async function invokeEngineActionWithApproval(action, args, opts) {
    if (typeof action !== 'string' || !VALID_ACTION_RE.test(action)) {
      throw new Error(`invalid engine action: ${String(action)}`);
    }
    const options = opts || {};
    const rpcCall = options.rpcCall || null;
    const confirmApproval = options.confirmApproval || null;
    const approvals = options.approvals || null;
    const onModalState = options.onModalState || null;
    const payload = args && typeof args === 'object' ? Object.assign({}, args) : {};

    if (!rpcCall) {
      return { status: 'executed', result: { action, offline: true } };
    }

    try {
      const result = await rpcCall(`/api/svc/engine/owo_engine_${action}`, payload);
      return { status: 'executed', result };
    } catch (err) {
      if (!isApprovalRequiredError(err)) {
        throw err;
      }
      const daemonApprovalId =
        err.approval_id || (err.error && err.error.approval_id) || (err.data && err.data.approval_id) || null;
      const card = approvals
        ? approvals.stage(
            action,
            `Confirm OwO Engine action: ${action}`,
            [`+ invoke owo_engine_${action} (opt-in prompt-user policy)`],
            JSON.stringify(payload),
            daemonApprovalId
          )
        : {
            approval_id: daemonApprovalId || `apr_${action}`,
            action,
            scope: `services.engine.${action}`,
            summary: `Confirm OwO Engine action: ${action}`,
            diff_lines: [`+ invoke owo_engine_${action} (opt-in prompt-user policy)`],
            danger: action === 'config_write',
          };

      if (typeof confirmApproval !== 'function') {
        return { status: 'staged', card };
      }

      if (onModalState) onModalState(card.approval_id);
      try {
        const ok = await confirmApproval({
          title: `Approve owo_engine_${action}`,
          badge: 'opt-in prompt-user',
          summary: card.summary,
          scope: card.scope,
          diffLines: card.diff_lines,
          danger: card.danger,
        });
        if (ok) {
          await rpcCall('/api/svc/engine/approval.confirm', {
            approval_id: card.approval_id,
          });
          const result = await rpcCall('/api/svc/engine/command.invoke', {
            command: `engine.${action}`,
            arguments: payload,
            approval_token: card.approval_id,
          });
          if (approvals) {
            approvals.approve(card.approval_id);
            approvals.consume(card.approval_id, action);
          }
          return { status: 'approved', card, result };
        }
        await rpcCall('/api/svc/engine/approval.deny', {
          approval_id: card.approval_id,
        });
        if (approvals) {
          approvals.deny(card.approval_id);
        }
        return { status: 'denied', card };
      } finally {
        if (onModalState) onModalState(null);
      }
    }
  }

  return Object.freeze({
    DEFAULT_TRANSLATE_SNAP_BITS,
    DEFAULT_ROTATE_SNAP_BAM,
    DEFAULT_SCALE_SNAP_BITS,
    OWO_THEMES,
    MODULAR_KIT,
    raycastPickScene,
    quantizeGizmoDrag,
    generatePalette256,
    inspectEntity,
    buildInspectorCommand,
    computeSceneHashHex,
    stepSceneDeterministic,
    createPieController,
    createReplayScrubber,
    createApprovalQueue,
    createDefaultScene,
    createEditorSession,
    isApprovalRequiredError,
    invokeEngineActionWithApproval,
  });
});
