/* OwO Engine Editor Core (Strict-CSP, pure integer/BigInt observer & command builder).
 * Thin client-side mirror matching crates/owo-engine-editor-ir deterministic contracts. */

(function initOwOEngineEditorCore(root, factory) {
  'use strict';
  if (typeof module === 'object' && module.exports) module.exports = factory();
  else root.OwOEngineEditorCore = factory();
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
  const ZERO_CHAIN = '0'.repeat(64);
  const AXES = ['x_bits', 'y_bits', 'z_bits'];
  const AXIS_LABELS = ['X', 'Y', 'Z'];
  const VALID_ACTION_RE = /^[a-z][a-z0-9_]{0,63}$/;
  const VALID_VEC3_AXES = new Set(AXES);
  const RESERVED_KEYS = new Set(['__proto__', 'constructor', 'prototype']);
  const AXIS_MASKS = {
    x: [1, 0, 0], y: [0, 1, 0], z: [0, 0, 1],
    xy: [1, 1, 0], xz: [1, 0, 1], yz: [0, 1, 1],
  };
  const HASH_SEEDS = [
    0x811c9dc5, 0x9e3779b9, 0x85ebca6b, 0xc2b2ae35,
    0x27d4eb2f, 0x165667b1, 0xd3a2646c, 0xfd7046c5,
  ];
  const PALETTE_ANCHORS = {
    canyon: [48, 22, 16, 228, 122, 68],
    dunes: [58, 44, 24, 242, 206, 132],
    alpine: [20, 42, 26, 138, 198, 118],
    glacier: [22, 38, 58, 196, 232, 250],
    retro: [28, 24, 44, 236, 184, 96],
  };

  const OWO_THEMES = Object.freeze([
    'owo_brass', 'midnight', 'nord', 'gruvbox', 'catppuccin',
    'tokyo_night', 'monochrome_dark', 'slate_light', 'monochrome_light',
  ]);

  const vec3 = (x, y, z) => ({ x_bits: x, y_bits: y, z_bits: z });
  const clone = (v) => JSON.parse(JSON.stringify(v));
  const sortEntities = (list) => list.sort((a, b) => (a.id < b.id ? -1 : a.id > b.id ? 1 : 0));
  const pushRing = (arr, cap, item) => { if (arr.length >= cap) arr.shift(); arr.push(item); };
  const hasOwn = (obj, key) => Object.prototype.hasOwnProperty.call(obj, key);

  const kitItem = (id, label, biome, tri_count, default_palette_index, hx, hy, hz, surface_tag) =>
    Object.freeze({
      id, label, biome, asset_path: `meshes/${id}.glb`, tri_count,
      default_palette_index, half_extents: vec3(hx, hy, hz), is_static: true, surface_tag,
    });

  const MODULAR_KIT = Object.freeze([
    kitItem('kit_box', 'Crate Block', 'retro', 12, 24, 65536, 65536, 65536, 1),
    kitItem('kit_ramp', 'Stunt Ramp', 'dunes', 48, 72, 196608, 65536, 262144, 2),
    kitItem('kit_canyon_arch', 'Red-Rock Arch', 'canyon', 280, 40, 393216, 262144, 131072, 3),
    kitItem('kit_pine_prop', 'Alpine Pine', 'alpine', 164, 120, 65536, 262144, 65536, 4),
    kitItem('kit_glacier_bridge', 'Glacier Bridge', 'glacier', 220, 196, 262144, 65536, 393216, 5),
    kitItem('kit_pillar', 'Stone Pillar', 'canyon', 96, 56, 65536, 327680, 65536, 3),
  ]);

  function parseStrictBigInt(v, label) {
    if (typeof v === 'bigint') return v;
    if (typeof v === 'number') {
      if (!Number.isInteger(v)) throw new Error(`${label} must be an integer`);
      return BigInt(v);
    }
    if (typeof v === 'string' && /^-?\d+$/.test(v.trim())) return BigInt(v.trim());
    throw new Error(`${label} must be a base-10 integer`);
  }

  function parseBoundedBigInt(raw, label, min, max, msg) {
    const n = parseStrictBigInt(raw, label);
    if (n < min || n > max) throw new Error(msg || `${label} must be in ${min}..=${max}`);
    return n;
  }

  function toBigIntSafe(v) {
    if (typeof v === 'bigint') return v;
    if (typeof v === 'number' && Number.isFinite(v)) return BigInt(Math.trunc(v));
    if (typeof v === 'string' && /^-?\d+$/.test(v.trim())) return BigInt(v.trim());
    return 0n;
  }

  const clampBigInt = (v, min, max) => (v < min ? min : v > max ? max : v);

  function clampInt(v, min, max) {
    const n = Math.trunc(Number(v) || 0);
    return n < min ? min : n > max ? max : n;
  }

  function snapBigInt(value, step) {
    const v = toBigIntSafe(value);
    const s = toBigIntSafe(step);
    if (s <= 1n) return v;
    const half = s / 2n;
    return ((v >= 0n ? v + half : v - half) / s) * s;
  }

  function snapBam(angle, step) {
    const a = Math.trunc(Number(angle) || 0) >>> 0;
    const s = Math.trunc(Number(step) || 0) >>> 0;
    if (s <= 1) return a;
    const rounded = ((BigInt(a) + BigInt(s) / 2n) / BigInt(s)) * BigInt(s);
    return Number(rounded & 0xffffffffn) >>> 0;
  }

  function isSafeRelativeAssetPath(p) {
    if (typeof p !== 'string' || p.length === 0 || p.length > 256) return false;
    if (p.startsWith('/') || p.startsWith('\\') || p.includes('\0') || p.includes('..')) return false;
    return /^[A-Za-z0-9._/-]+$/.test(p);
  }

  function isValidIdentifier(id) {
    return typeof id === 'string' && !RESERVED_KEYS.has(id) && /^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$/.test(id);
  }

  function normalizeSimInput(inp) {
    return {
      move_x: Math.trunc(Number(inp && inp.move_x) || 0),
      move_z: Math.trunc(Number(inp && inp.move_z) || 0),
      buttons: Math.trunc(Number(inp && inp.buttons) || 0) >>> 0,
    };
  }

  function normalizeMirrorInput(inp) {
    return {
      buttons: Math.trunc(Number(inp && inp.buttons) || 0) >>> 0,
      move_x: clampInt(inp && inp.move_x, -32767, 32767),
      move_z: clampInt(inp && inp.move_z, -32767, 32767),
    };
  }

  function scaledHalfExtent(baseBits, scaleBits) {
    const prod = (BigInt(Math.abs(Math.trunc(Number(baseBits) || 0))) *
      BigInt(Math.abs(Math.trunc(Number(scaleBits) || 0)))) >> 16n;
    return prod <= 0n ? FIXED_SCALE : prod > MAX_LOCAL_COORD_BITS ? MAX_LOCAL_COORD_BITS : prod;
  }

  function entityAabb(entity) {
    const compObj = (entity && entity.components) || {};
    let volume = null;
    for (const k of Object.keys(compObj).sort()) {
      const c = compObj[k];
      if (c && (c.kind === 'collider' || c.kind === 'trigger')) { volume = c; break; }
    }
    const base = (volume && volume.half_extents) || vec3(65536, 65536, 65536);
    const scale = (entity && entity.transform && entity.transform.scale) || vec3(65536, 65536, 65536);
    const pos = (entity && entity.transform && entity.transform.position) || vec3(0, 0, 0);
    const min = {};
    const max = {};
    for (const axis of AXES) {
      const h = scaledHalfExtent(base[axis], scale[axis]);
      const p = toBigIntSafe(pos[axis]);
      min[axis] = p - h;
      max[axis] = p + h;
    }
    return { min, max };
  }

  function intersectRayAabb(aabb, ray) {
    const dirs = AXES.map((a) => toBigIntSafe(ray.direction[a]));
    if (dirs[0] === 0n && dirs[1] === 0n && dirs[2] === 0n) return null;
    let tMin = 0n;
    let tMax = (1n << 63n) - 1n;
    for (let i = 0; i < 3; i += 1) {
      const a = AXES[i];
      const orig = toBigIntSafe(ray.origin[a]);
      const d = dirs[i];
      if (d === 0n) {
        if (orig < aabb.min[a] || orig > aabb.max[a]) return null;
        continue;
      }
      const t0 = ((aabb.min[a] - orig) * FIXED_SCALE) / d;
      const t1 = ((aabb.max[a] - orig) * FIXED_SCALE) / d;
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
      if (t !== null && (best === null || t < best.distance_bits || (t === best.distance_bits && entity.id < best.entity_id))) {
        best = { entity_id: entity.id, distance_bits: t };
      }
    }
    return best;
  }

  function quantizeGizmoDrag(entity, drag, snapConfig) {
    const snap = Object.assign({
      translate_grid_bits: DEFAULT_TRANSLATE_SNAP_BITS,
      rotate_snap_bam: DEFAULT_ROTATE_SNAP_BAM,
      scale_step_bits: DEFAULT_SCALE_SNAP_BITS,
    }, snapConfig || {});

    const pos = entity.transform.position;
    const scl = entity.transform.scale;
    const next = {
      yaw_bam: entity.transform.yaw_bam >>> 0,
      position: vec3(
        Number(clampBigInt(toBigIntSafe(pos.x_bits), -MAX_LOCAL_COORD_BITS, MAX_LOCAL_COORD_BITS)),
        Number(clampBigInt(toBigIntSafe(pos.y_bits), -MAX_LOCAL_COORD_BITS, MAX_LOCAL_COORD_BITS)),
        Number(clampBigInt(toBigIntSafe(pos.z_bits), -MAX_LOCAL_COORD_BITS, MAX_LOCAL_COORD_BITS))
      ),
      scale: vec3(Math.trunc(scl.x_bits), Math.trunc(scl.y_bits), Math.trunc(scl.z_bits)),
    };

    const maxH = [0n, 0n, 0n];
    for (const comp of Object.values(entity.components || {})) {
      if (comp && (comp.kind === 'collider' || comp.kind === 'trigger') && comp.half_extents) {
        AXES.forEach((a, i) => {
          const h = BigInt(Math.abs(Math.trunc(comp.half_extents[a] || 0)));
          if (h > maxH[i]) maxH[i] = h;
        });
      }
    }
    const mask = AXIS_MASKS[drag.axis] || [1, 1, 1];

    if (drag.mode === 'translate') {
      const step = toBigIntSafe(snap.translate_grid_bits);
      const d = drag.delta_pos || vec3(0, 0, 0);
      AXES.forEach((a, i) => {
        if (!mask[i]) return;
        const lim = MAX_LOCAL_COORD_BITS > maxH[i] ? MAX_LOCAL_COORD_BITS - maxH[i] : 0n;
        const raw = toBigIntSafe(pos[a]) + toBigIntSafe(d[a]);
        next.position[a] = Number(clampBigInt(snapBigInt(raw, step), -lim, lim));
      });
    } else if (drag.mode === 'rotate') {
      const mod32 = 1n << 32n;
      const wrapped = Number((((BigInt(next.yaw_bam) + toBigIntSafe(drag.delta_yaw_bam || 0)) % mod32) + mod32) % mod32) >>> 0;
      next.yaw_bam = snapBam(wrapped, snap.rotate_snap_bam);
    } else if (drag.mode === 'scale') {
      const step = BigInt(Math.max(0, Math.trunc(snap.scale_step_bits)));
      const d = drag.delta_scale || vec3(0, 0, 0);
      AXES.forEach((a, i) => {
        if (!mask[i]) return;
        const raw = BigInt(next.scale[a]) + toBigIntSafe(d[a]);
        next.scale[a] = clampInt(Number(snapBigInt(raw, step)), MIN_GIZMO_SCALE_BITS, MAX_GIZMO_SCALE_BITS);
      });
    }
    return { op: 'set_transform', id: entity.id, transform: next };
  }

  function interpChannel(base, accent, ramp, shade, phase) {
    const shift = ((ramp + phase) % 16) * 4;
    const lo = Math.min(220, base + shift);
    const hi = Math.min(255, accent + Math.trunc(shift / 2));
    const delta = Math.trunc((Math.abs(hi - lo) * shade) / 15);
    return clampInt(hi >= lo ? lo + delta : lo - delta, 0, 255);
  }

  function generatePalette256(preset) {
    const key = hasOwn(PALETTE_ANCHORS, preset) ? preset : 'retro';
    const [br, bg, bb, ar, ag, ab] = PALETTE_ANCHORS[key];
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

  const COMP_FIELDS = {
    mesh_ref: [
      ['asset_path', 'Mesh Asset', 'MeshRef', 'asset_path'],
      ['palette_index', 'Palette Index', 'MeshRef', 'int', { min: 0, max: 255 }],
      ['cast_shadow', 'Cast Shadow', 'MeshRef', 'bool'],
    ],
    script_ref: [
      ['script_path', 'Rhai Script', 'ScriptRef', 'asset_path'],
      ['entry_hook', 'Entry Hook', 'ScriptRef', 'text'],
    ],
    collider: [
      ['is_static', 'Static Collider', 'Collider', 'bool'],
      ['surface_tag', 'Surface Tag', 'Collider', 'int', { min: 0, max: 65535 }],
    ],
    trigger: [['event_name', 'Trigger Event', 'Trigger', 'text']],
    tag: [['value', 'Tag', 'Tag', 'text']],
  };

  function inspectEntity(entity) {
    if (!entity) return null;
    const maxCoord = Number(MAX_LOCAL_COORD_BITS);
    const f = (path, label, schemaType, kind, value, extra) =>
      Object.assign({ path, label, schemaType, kind, readOnly: false, value }, extra || {});
    const fields = [
      f('id', 'Entity ID', 'EntityIr.id', 'text', entity.id, { readOnly: true }),
      f('enabled', 'Enabled', 'EntityIr.enabled', 'bool', Boolean(entity.enabled)),
      ...AXES.map((a, i) => f(`transform.position.${a}`, `Position ${AXIS_LABELS[i]} (I48F16)`, 'IrWorldVec3', 'int', entity.transform.position[a], { min: -maxCoord, max: maxCoord })),
      f('transform.yaw_bam', 'Yaw (BAM u32)', 'TransformIr.yaw_bam', 'uint32', entity.transform.yaw_bam >>> 0, { min: 0, max: 0xffffffff }),
      ...AXES.map((a, i) => f(`transform.scale.${a}`, `Scale ${AXIS_LABELS[i]} (I16F16)`, 'IrFixedVec3', 'int', entity.transform.scale[a], { min: MIN_GIZMO_SCALE_BITS, max: MAX_GIZMO_SCALE_BITS })),
    ];
    const compObj = entity.components || {};
    for (const key of Object.keys(compObj).sort()) {
      const c = compObj[key];
      const spec = c && COMP_FIELDS[c.kind];
      if (!spec) continue;
      for (const [prop, label, type, kind, extra] of spec) {
        fields.push(f(`components.${key}.${prop}`, `${key}: ${label}`, `ComponentIr::${type}.${prop}`, kind, kind === 'bool' ? Boolean(c[prop]) : c[prop], extra));
      }
    }
    return { entity_id: entity.id, schema_ref: '#/definitions/EntityIr', fields };
  }

  function buildInspectorCommand(entity, path, rawValue) {
    if (!entity) throw new Error('no entity selected');
    if (path === 'enabled') return { op: 'set_entity_enabled', id: entity.id, enabled: Boolean(rawValue) };

    if (path.startsWith('transform.')) {
      const next = clone(entity.transform);
      const parts = path.split('.');
      if (path === 'transform.yaw_bam') {
        next.yaw_bam = Number(parseBoundedBigInt(rawValue, 'yaw_bam', 0n, 0xffffffffn, 'yaw_bam out of u32 bounds')) >>> 0;
      } else if ((parts[1] === 'position' || parts[1] === 'scale') && parts.length === 3 && VALID_VEC3_AXES.has(parts[2])) {
        const axis = parts[2];
        if (parts[1] === 'position') {
          next.position[axis] = Number(parseBoundedBigInt(
            rawValue, `position.${axis}`, -MAX_LOCAL_COORD_BITS, MAX_LOCAL_COORD_BITS, `position ${axis} exceeds |coord| <= 16384`
          ));
        } else {
          const bits = parseStrictBigInt(rawValue, `scale.${axis}`);
          next.scale[axis] = Number(clampBigInt(bits, BigInt(MIN_GIZMO_SCALE_BITS), BigInt(MAX_GIZMO_SCALE_BITS)));
        }
      } else {
        throw new Error(`unknown transform field: ${path}`);
      }
      return { op: 'set_transform', id: entity.id, transform: next };
    }

    if (path.startsWith('components.')) {
      const [, key, prop] = path.split('.');
      if (!isValidIdentifier(key) || !entity.components || !hasOwn(entity.components, key)) {
        throw new Error(`component '${key}' not found`);
      }
      const nextComp = clone(entity.components[key]);
      if (prop === 'asset_path' || prop === 'script_path') {
        if (!isSafeRelativeAssetPath(String(rawValue))) throw new Error('asset path failed relative path guard');
        nextComp[prop] = String(rawValue);
      } else if (prop === 'palette_index') {
        nextComp.palette_index = Number(parseBoundedBigInt(rawValue, 'palette_index', 0n, 255n));
      } else if (prop === 'surface_tag') {
        nextComp.surface_tag = Number(parseBoundedBigInt(rawValue, 'surface_tag', 0n, 65535n));
      } else if (prop === 'cast_shadow' || prop === 'is_static') {
        nextComp[prop] = Boolean(rawValue);
      } else if (prop === 'entry_hook' || prop === 'event_name') {
        if (!isValidIdentifier(String(rawValue))) throw new Error(`${prop} must be a valid identifier`);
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

  function fnv1a32(text, seed, offset) {
    let h = seed >>> 0;
    for (let i = 0; i < text.length; i += 1) {
      h ^= offset === null ? text.charCodeAt(i) : (text.charCodeAt(i) + offset) & 0xff;
      h = Math.imul(h, 0x01000193) >>> 0;
    }
    return h;
  }

  const computeSceneDigestWord = (scene) => fnv1a32(JSON.stringify(scene), 0x811c9dc5, null) | 0;

  function computeHashHex(text) {
    // Deterministic 256-bit integer digest (8 x 32-bit FNV-1a lanes with distinct seeds).
    let out = '';
    for (let lane = 0; lane < 8; lane += 1) {
      out += fnv1a32(text, HASH_SEEDS[lane], lane * 31).toString(16).padStart(8, '0');
    }
    return out;
  }

  const computeSceneHashHex = (scene) => computeHashHex(JSON.stringify(scene));
  const chainStepHash = (prevChainHex, tick, stateHashHex) => computeHashHex(`${prevChainHex}|${tick}|${stateHashHex}`);

  function makeDefaultEntity(id, kitIdx, pos, isStatic, extraComponents) {
    const k = MODULAR_KIT[kitIdx];
    return {
      id,
      enabled: true,
      transform: { yaw_bam: 0, position: pos, scale: vec3(65536, 65536, 65536) },
      components: Object.assign({
        mesh: { kind: 'mesh_ref', asset_path: k.asset_path, palette_index: k.default_palette_index, cast_shadow: true },
        collider: { kind: 'collider', is_static: isStatic, surface_tag: k.surface_tag, half_extents: clone(k.half_extents) },
      }, extraComponents || {}),
    };
  }

  function createDefaultScene() {
    return {
      schema_version: 1,
      name: 'sxs_editor_mvp',
      world_seed: 42,
      entities: [
        makeDefaultEntity('hero_sxs', 0, vec3(0, 0, 0), false, { role: { kind: 'tag', value: 'hero' } }),
        makeDefaultEntity('ramp_01', 1, vec3(0, 0, 10 * 65536), true),
        makeDefaultEntity('arch_01', 2, vec3(12 * 65536, 0, 0), true),
      ],
    };
  }

  function applyCommandToScene(next, cmd, depth) {
    if (depth > 32) throw new Error('batch depth exceeded');
    const findEntity = (id) => {
      const ent = next.entities.find((e) => e.id === id);
      if (!ent) throw new Error(`entity '${id}' not found`);
      return ent;
    };
    if (cmd.op === 'spawn_entity') {
      if (!isValidIdentifier(cmd.entity.id)) throw new Error('invalid entity id');
      if (next.entities.some((e) => e.id === cmd.entity.id)) throw new Error('duplicate entity id');
      next.entities.push(clone(cmd.entity));
    } else if (cmd.op === 'despawn_entity') {
      const idx = next.entities.findIndex((e) => e.id === cmd.id);
      if (idx === -1) throw new Error(`entity '${cmd.id}' not found`);
      next.entities.splice(idx, 1);
    } else if (cmd.op === 'set_transform') {
      findEntity(cmd.id).transform = clone(cmd.transform);
    } else if (cmd.op === 'set_component') {
      if (!isValidIdentifier(cmd.key)) throw new Error(`invalid component key '${cmd.key}'`);
      findEntity(cmd.id).components[cmd.key] = clone(cmd.component);
    } else if (cmd.op === 'remove_component') {
      if (!isValidIdentifier(cmd.key)) throw new Error(`invalid component key '${cmd.key}'`);
      const ent = findEntity(cmd.id);
      if (!hasOwn(ent.components, cmd.key)) throw new Error(`component '${cmd.key}' not found`);
      delete ent.components[cmd.key];
    } else if (cmd.op === 'set_entity_enabled') {
      findEntity(cmd.id).enabled = Boolean(cmd.enabled);
    } else if (cmd.op === 'set_scene_meta') {
      if (typeof cmd.name === 'string') next.name = cmd.name;
      if (cmd.world_seed !== undefined && cmd.world_seed !== null) {
        next.world_seed = Number(parseStrictBigInt(cmd.world_seed, 'world_seed'));
      }
    } else if (cmd.op === 'batch') {
      if (!Array.isArray(cmd.commands) || cmd.commands.length === 0) throw new Error('batch command must be non-empty');
      for (const sub of cmd.commands) applyCommandToScene(next, sub, depth + 1);
    } else {
      throw new Error(`unsupported EditorCommand op: ${cmd.op}`);
    }
  }

  function isStaticEntity(entity) {
    const comps = (entity && entity.components) || {};
    return Object.values(comps).some((c) => c && c.kind === 'collider' && c.is_static);
  }

  function stepSceneDeterministic(scene, input) {
    const next = clone(scene);
    const dx = toBigIntSafe(input && input.move_x !== undefined ? input.move_x : 0);
    const dz = toBigIntSafe(input && input.move_z !== undefined ? input.move_z : 0);
    if (dx !== 0n || dz !== 0n) {
      for (const ent of next.entities) {
        if (!ent.enabled || isStaticEntity(ent)) continue;
        ent.transform.position.x_bits = Number(clampBigInt(toBigIntSafe(ent.transform.position.x_bits) + dx, -MAX_LOCAL_COORD_BITS, MAX_LOCAL_COORD_BITS));
        ent.transform.position.z_bits = Number(clampBigInt(toBigIntSafe(ent.transform.position.z_bits) + dz, -MAX_LOCAL_COORD_BITS, MAX_LOCAL_COORD_BITS));
      }
    }
    return next;
  }

  function replaySegment(startJson, startHash, startChain, startTick, targetTick, inputs, opts) {
    let cur = JSON.parse(startJson);
    let stateHash = startHash;
    let chainHash = startChain;
    const faultTick = opts && opts.faultTick !== undefined ? opts.faultTick : null;
    const onStep = opts && opts.onStep ? opts.onStep : null;
    for (let t = startTick; t < targetTick; t += 1) {
      cur = stepSceneDeterministic(cur, inputs[t]);
      const nextTick = t + 1;
      if (faultTick !== null && nextTick === faultTick && cur.entities[0]) {
        cur.entities[0].transform.position.x_bits += 1;
      }
      const sceneJson = JSON.stringify(cur);
      stateHash = computeHashHex(sceneJson);
      chainHash = chainStepHash(chainHash, nextTick, stateHash);
      if (onStep) onStep(nextTick, sceneJson, stateHash, chainHash, cur);
    }
    return { scene: cur, stateHash, chainHash, ticksReplayed: targetTick - startTick };
  }

  function diffScenes(expectedScene, actualScene) {
    const diffs = [];
    const push = (system, field, expected, actual) => diffs.push({ system, field, expected: String(expected), actual: String(actual) });
    const len = Math.max(expectedScene.entities.length, actualScene.entities.length);
    for (let i = 0; i < len; i += 1) {
      const a = expectedScene.entities[i];
      const b = actualScene.entities[i];
      if (!a || !b) { push('entities', 'presence', a ? a.id : 'missing', b ? b.id : 'missing'); continue; }
      for (const axis of AXES) {
        if (a.transform.position[axis] !== b.transform.position[axis]) {
          push('transform', `${a.id}.position.${axis}`, a.transform.position[axis], b.transform.position[axis]);
        }
      }
      if ((a.transform.yaw_bam >>> 0) !== (b.transform.yaw_bam >>> 0)) {
        push('transform', `${a.id}.yaw_bam`, a.transform.yaw_bam >>> 0, b.transform.yaw_bam >>> 0);
      }
    }
    return diffs;
  }

  function createPieController(getScene, applyScene, options) {
    const cap = clampInt((options && options.snapshotCapacity) || 1024, 1, 4096);
    const pie = {
      mode: 'stopped', tick: 0, prePlayJson: null, prePlayHash: null,
      currentScene: null, currentHash: null, chainHash: null,
      snapshots: [], inputs: [], lastRestoreReport: null,
    };
    const assertActive = () => { if (pie.mode === 'stopped') throw new Error('PIE session not active'); };
    const notifyScene = (scene) => { if (typeof applyScene === 'function') applyScene(scene); };

    function startPlay() {
      if (pie.mode !== 'stopped') throw new Error('PIE session already active');
      const snapJson = JSON.stringify(getScene());
      const stateHash = computeHashHex(snapJson);
      const chainHash = chainStepHash(ZERO_CHAIN, 0, stateHash);
      Object.assign(pie, {
        mode: 'playing', tick: 0, prePlayJson: snapJson, prePlayHash: stateHash,
        currentScene: JSON.parse(snapJson), currentHash: stateHash, chainHash, snapshots: [], inputs: [],
      });
      pushRing(pie.snapshots, cap, { tick: 0, sceneJson: snapJson, stateHash, chainHash });
      return { mode: pie.mode, tick: 0, pre_play_hash: stateHash };
    }

    function stepForward(input) {
      assertActive();
      if (pie.inputs.length >= MAX_SCRUBBER_TICKS) throw new Error(`PIE timeline exceeds ${MAX_SCRUBBER_TICKS} ticks`);
      const norm = normalizeSimInput(input);
      const nextScene = stepSceneDeterministic(pie.currentScene, norm);
      const nextJson = JSON.stringify(nextScene);
      const nextTick = pie.tick + 1;
      const nextHash = computeHashHex(nextJson);
      const nextChain = chainStepHash(pie.chainHash, nextTick, nextHash);
      Object.assign(pie, { tick: nextTick, currentScene: nextScene, currentHash: nextHash, chainHash: nextChain });
      pie.inputs.push(norm);
      pushRing(pie.snapshots, cap, { tick: nextTick, sceneJson: nextJson, stateHash: nextHash, chainHash: nextChain });
      notifyScene(JSON.parse(nextJson));
      return { tick: nextTick, state_hash: nextHash, chain_hash: nextChain };
    }

    function stepBackward() {
      assertActive();
      if (pie.tick === 0) throw new Error('cannot step backward before tick 0');
      const target = pie.tick - 1;
      const snap = target === 0
        ? { tick: 0, sceneJson: pie.prePlayJson, stateHash: pie.prePlayHash, chainHash: chainStepHash(ZERO_CHAIN, 0, pie.prePlayHash) }
        : pie.snapshots.find((s) => s.tick === target) || null;
      if (!snap) throw new Error(`snapshot for tick ${target} evicted`);
      Object.assign(pie, {
        tick: target, currentScene: JSON.parse(snap.sceneJson), currentHash: snap.stateHash,
        chainHash: snap.chainHash, snapshots: pie.snapshots.filter((s) => s.tick <= target), mode: 'paused',
      });
      pie.inputs.length = target;
      notifyScene(JSON.parse(snap.sceneJson));
      return { tick: target, state_hash: snap.stateHash, chain_hash: snap.chainHash };
    }

    function stopAndRestore() {
      assertActive();
      const ticksElapsed = pie.tick;
      const restoredScene = JSON.parse(pie.prePlayJson);
      const restoredHash = computeSceneHashHex(restoredScene);
      Object.assign(pie, {
        mode: 'stopped', tick: 0, currentScene: restoredScene, currentHash: restoredHash,
        chainHash: chainStepHash(ZERO_CHAIN, 0, restoredHash), snapshots: [], inputs: [],
      });
      notifyScene(restoredScene);
      pie.lastRestoreReport = {
        restored_tick: 0, pre_play_hash: pie.prePlayHash, restored_hash: restoredHash,
        exact_match: restoredHash === pie.prePlayHash, ticks_elapsed_before_stop: ticksElapsed,
      };
      return pie.lastRestoreReport;
    }

    return {
      state: pie, startPlay, stepForward, stepBackward, stopAndRestore,
      pause: () => { assertActive(); pie.mode = 'paused'; return pie.mode; },
      resume: () => { assertActive(); pie.mode = 'playing'; return pie.mode; },
    };
  }

  function createReplayScrubber(baseScene, initialInputs, options) {
    const cap = clampInt((options && options.snapshotCapacity) || 256, 1, 4096);
    const inputs = Array.isArray(initialInputs) ? initialInputs.map(normalizeSimInput) : [];
    if (inputs.length > MAX_SCRUBBER_TICKS) throw new Error(`timeline exceeds ${MAX_SCRUBBER_TICKS} ticks`);
    const baseJson = JSON.stringify(baseScene);
    const baseHash = computeHashHex(baseJson);
    const baseChain = chainStepHash(ZERO_CHAIN, 0, baseHash);

    const state = {
      cursorTick: 0, totalTicks: inputs.length, currentScene: JSON.parse(baseJson),
      stateHash: baseHash, chainHash: baseChain, inputs, snapshots: [],
    };

    function simulateAll() {
      state.snapshots = [];
      pushRing(state.snapshots, cap, { tick: 0, sceneJson: baseJson, stateHash: baseHash, chainHash: baseChain });
      const res = replaySegment(baseJson, baseHash, baseChain, 0, state.inputs.length, state.inputs, {
        onStep: (tick, sceneJson, stateHash, chainHash) => pushRing(state.snapshots, cap, { tick, sceneJson, stateHash, chainHash }),
      });
      Object.assign(state, {
        cursorTick: state.inputs.length, totalTicks: state.inputs.length,
        currentScene: res.scene, stateHash: res.stateHash, chainHash: res.chainHash,
        finalStateHash: res.stateHash, finalChainHash: res.chainHash,
      });
    }
    simulateAll();

    function seek(targetTick) {
      const target = Math.trunc(Number(targetTick));
      if (!Number.isInteger(target) || target < 0 || target > state.totalTicks) {
        throw new Error(`seek tick ${targetTick} out of range 0..=${state.totalTicks}`);
      }
      let nearest = null;
      for (const s of state.snapshots) {
        if (s.tick <= target && (!nearest || s.tick > nearest.tick)) nearest = s;
      }
      const res = replaySegment(
        nearest ? nearest.sceneJson : baseJson,
        nearest ? nearest.stateHash : baseHash,
        nearest ? nearest.chainHash : baseChain,
        nearest ? nearest.tick : 0,
        target,
        state.inputs
      );
      Object.assign(state, { cursorTick: target, currentScene: res.scene, stateHash: res.stateHash, chainHash: res.chainHash });
      return {
        tick: target, total_ticks: state.totalTicks,
        state_hash: res.stateHash, chain_hash: res.chainHash, ticks_replayed: res.ticksReplayed,
      };
    }

    function editInputAndResimulate(tickIndex, replacement) {
      const idx = Math.trunc(Number(tickIndex));
      if (!Number.isInteger(idx) || idx < 0 || idx >= state.totalTicks) {
        throw new Error(`edit tick_index ${tickIndex} out of range 0..${state.totalTicks}`);
      }
      state.inputs[idx] = normalizeSimInput(replacement);
      simulateAll();
      return {
        edited_tick_index: idx, total_ticks: state.totalTicks,
        final_state_hash: state.stateHash, final_chain_hash: state.chainHash,
      };
    }

    function verifyHeadlessParity() {
      let cursorH = state.cursorTick === 0 ? baseHash : null;
      let cursorC = state.cursorTick === 0 ? baseChain : null;
      const res = replaySegment(baseJson, baseHash, baseChain, 0, state.inputs.length, state.inputs, {
        onStep: (tick, _json, h, c) => {
          if (tick === state.cursorTick) { cursorH = h; cursorC = c; }
        },
      });
      return {
        ticks_verified: state.inputs.length,
        final_state_hash: res.stateHash,
        final_chain_hash: res.chainHash,
        matches: res.stateHash === state.finalStateHash && res.chainHash === state.finalChainHash &&
          cursorH === state.stateHash && cursorC === state.chainHash,
      };
    }

    function runBisect(corruptTick) {
      const total = state.totalTicks;
      const maxProbes = (total <= 1 ? 0 : 32 - Math.clz32(total - 1)) + 1;
      const fault = corruptTick !== undefined && corruptTick !== null ? Math.trunc(Number(corruptTick)) : null;
      if (total === 0) {
        return { total_ticks: 0, probes: 0, max_probes: 1, diverged: false, divergent_tick: null, diffs: [] };
      }
      const runTo = (tick, withFault) =>
        replaySegment(baseJson, baseHash, baseChain, 0, tick, state.inputs, { faultTick: withFault ? fault : null });

      let probes = 1;
      let bestRef = runTo(total, false);
      let bestCand = runTo(total, true);
      if (bestRef.chainHash === bestCand.chainHash) {
        return { total_ticks: total, probes, max_probes: maxProbes, diverged: false, divergent_tick: null, diffs: [] };
      }
      let lo = 1;
      let hi = total;
      while (lo < hi) {
        const mid = Math.floor((lo + hi) / 2);
        probes += 1;
        const r = runTo(mid, false);
        const c = runTo(mid, true);
        if (r.chainHash !== c.chainHash) { hi = mid; bestRef = r; bestCand = c; }
        else lo = mid + 1;
      }
      return {
        total_ticks: total, probes, max_probes: maxProbes, diverged: true, divergent_tick: lo,
        expected_state_hash: bestRef.stateHash, actual_state_hash: bestCand.stateHash,
        expected_chain_hash: bestRef.chainHash, actual_chain_hash: bestCand.chainHash,
        diffs: diffScenes(bestRef.scene, bestCand.scene),
      };
    }

    return { state, seek, editInputAndResimulate, verifyHeadlessParity, runBisect };
  }

  function createApprovalQueue() {
    let nextSeq = 0;
    const byId = new Map();
    const order = [];

    function requireCard(approvalId, expectedStatus, verb, expectedAction) {
      const card = byId.get(approvalId);
      if (!card) throw new Error(`unknown approval card: ${approvalId}`);
      if (expectedAction !== undefined && card.action !== expectedAction) {
        throw new Error(`approval action mismatch: expected ${expectedAction}, got ${card.action}`);
      }
      if (card.status !== expectedStatus) throw new Error(`cannot ${verb} card in status ${card.status}`);
      return card;
    }

    function stage(action, summary, diffLines, argsCanonical, daemonApprovalId) {
      if (typeof action !== 'string' || !VALID_ACTION_RE.test(action)) {
        throw new Error(`invalid engine approval action: ${String(action)}`);
      }
      nextSeq += 1;
      const argsDigest = computeHashHex(`${action}\0${String(argsCanonical || '{}')}`);
      const approvalId = typeof daemonApprovalId === 'string' && daemonApprovalId.length > 0
        ? daemonApprovalId
        : `apr_${nextSeq.toString(16).padStart(16, '0')}${argsDigest.slice(0, 16)}`;
      const card = {
        approval_id: approvalId, action, scope: `services.engine.${action}`,
        summary: String(summary || `Approve owo_engine_${action}`),
        diff_lines: Array.isArray(diffLines) ? diffLines.slice() : [],
        args_digest: argsDigest, danger: action === 'config_write', status: 'pending',
      };
      if (byId.has(approvalId)) {
        const idx = order.indexOf(approvalId);
        if (idx !== -1) order.splice(idx, 1);
      }
      byId.set(approvalId, card);
      order.push(approvalId);
      while (order.length > MAX_APPROVAL_CARDS) byId.delete(order.shift());
      return Object.assign({}, card);
    }

    const transition = (id, from, to, verb, expectedAction) => {
      const card = requireCard(id, from, verb, expectedAction);
      card.status = to;
      return Object.assign({}, card);
    };

    return {
      stage,
      approve: (id) => transition(id, 'pending', 'approved', 'approve'),
      deny: (id) => transition(id, 'pending', 'denied', 'deny'),
      consume: (id, expectedAction) => transition(id, 'approved', 'consumed', 'consume', expectedAction),
      get: (id) => (byId.has(id) ? Object.assign({}, byId.get(id)) : null),
      cards: () => order.map((id) => Object.assign({}, byId.get(id))),
      pendingCount: () => Array.from(byId.values()).filter((c) => c.status === 'pending').length,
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
      scene: opts.initialScene ? clone(opts.initialScene) : createDefaultScene(),
      revision: 0, undoStack: [], redoStack: [],
      selectedEntityId: 'hero_sxs', gizmoMode: 'translate', gizmoAxis: 'xz',
      palettePreset: 'retro', selectedPaletteIndex: 24, theme: 'owo_brass',
      viewportPath: 'docked_metal_stage',
      stageRect: { seq: 0, x_px: 0, y_px: 0, width_px: 1280, height_px: 720, backing_scale_milli: 2000, visible: true, mux_frontmost: true },
      lastPick: null, hud: hudBuffer,
      mirror: {
        owner: { owner: 'human' },
        agentSelectedEntityId: null,
        agentCamera: { entity_id: null, position_bits: [0, 0, 0], yaw_bam: 0 },
        lastInput: { buttons: 0, move_x: 0, move_z: 0 },
        playTick: 0, playStateHash: ZERO_CHAIN, commandSeq: 0, activityFeed: [],
      },
    };

    function recordMirrorActivity(actor, kind, summary, entityId) {
      state.mirror.commandSeq += 1;
      pushRing(state.mirror.activityFeed, MAX_ACTIVITY_FEED, {
        seq: state.mirror.commandSeq, actor, kind, summary,
        revision: state.revision, tick: state.mirror.playTick, entity_id: entityId || null,
      });
      return state.mirror.commandSeq;
    }

    function refreshAgentSelection(hintedEntityId) {
      const targetId = hintedEntityId || state.mirror.agentSelectedEntityId;
      const ent = targetId ? state.scene.entities.find((e) => e.id === targetId) : null;
      if (ent) {
        state.mirror.agentSelectedEntityId = ent.id;
        state.mirror.agentCamera = {
          entity_id: ent.id,
          position_bits: AXES.map((a) => ent.transform.position[a]),
          yaw_bam: ent.transform.yaw_bam >>> 0,
        };
        return;
      }
      state.mirror.agentSelectedEntityId = null;
      state.mirror.agentCamera.entity_id = null;
    }

    function applyLocalCommand(cmd, serverRevision) {
      const prev = JSON.stringify(state.scene);
      const next = JSON.parse(prev);
      applyCommandToScene(next, cmd, 0);
      sortEntities(next.entities);
      pushRing(state.undoStack, 256, prev);
      state.redoStack.length = 0;
      state.scene = next;
      state.revision = typeof serverRevision === 'number' && Number.isInteger(serverRevision) ? serverRevision : state.revision + 1;
      syncHudSlots(0);
      return state.revision;
    }

    async function dispatchCommand(cmd) {
      const resp = rpcCall ? await rpcCall('/api/svc/engine/owo_engine_scene_mutate', { command: cmd }) : null;
      const rev = applyLocalCommand(cmd, resp && resp.revision);
      refreshAgentSelection(null);
      recordMirrorActivity('human', 'human_edit', cmd.op || 'edit', primaryEntityIdFromCommand(cmd));
      return rev;
    }

    const assertActor = (id) => { if (!isValidIdentifier(id)) throw new Error(`invalid actor id: ${id}`); };
    const formatInputSummary = (prefix, tick, inp) =>
      `${prefix}=${tick} btn=0x${inp.buttons.toString(16)} move=(${inp.move_x},${inp.move_z})`;
    const writeU64 = (loIdx, hiIdx, val) => {
      state.hud[loIdx] = Number(val & 0xffffffffn) | 0;
      state.hud[hiIdx] = Number((val >> 32n) & 0xffffffffn) | 0;
    };

    function applyAgentEdit(agentId, cmd, serverRevision) {
      assertActor(agentId);
      const targetId = primaryEntityIdFromCommand(cmd);
      const rev = applyLocalCommand(cmd, serverRevision);
      refreshAgentSelection(targetId);
      recordMirrorActivity(agentId, 'agent_edit', `${cmd.op}:${targetId || 'scene'}`, targetId);
      return rev;
    }

    function releaseToAgent(agentId) {
      assertActor(agentId);
      state.mirror.owner = { owner: 'agent', agent_id: agentId };
      return recordMirrorActivity(agentId, 'agent_resumed', `agent_control:${agentId}`, state.mirror.agentSelectedEntityId);
    }

    function recordPlayTick(actor, kind, prefix, tick, input, stateHash, camera) {
      const nextTick = Math.trunc(Number(tick));
      if (!Number.isInteger(nextTick) || nextTick < state.mirror.playTick) {
        throw new Error(`stale play tick ${tick} (latest ${state.mirror.playTick})`);
      }
      const norm = normalizeMirrorInput(input);
      state.mirror.playTick = nextTick;
      state.mirror.lastInput = norm;
      if (typeof stateHash === 'string' && stateHash.length > 0) state.mirror.playStateHash = stateHash;
      if (camera && typeof camera === 'object') {
        const validEntity = camera.entity_id && state.scene.entities.some((e) => e.id === camera.entity_id) ? camera.entity_id : null;
        state.mirror.agentSelectedEntityId = validEntity;
        state.mirror.agentCamera = {
          entity_id: validEntity,
          position_bits: Array.isArray(camera.position_bits) ? camera.position_bits.slice(0, 3).map((v) => Math.trunc(Number(v) || 0)) : [0, 0, 0],
          yaw_bam: Math.trunc(Number(camera.yaw_bam) || 0) >>> 0,
        };
      }
      return recordMirrorActivity(actor, kind, formatInputSummary(prefix, nextTick, norm), state.mirror.agentSelectedEntityId);
    }

    function applyAgentPlayTick(agentId, tick, input, stateHash, camera) {
      assertActor(agentId);
      if (state.mirror.owner.owner !== 'agent') throw new Error('human currently owns play control; agent play tick rejected');
      if (state.mirror.owner.agent_id !== agentId) throw new Error(`agent '${state.mirror.owner.agent_id}' owns play control`);
      return recordPlayTick(agentId, 'agent_play_tick', 'tick', tick, input, stateHash, camera);
    }

    function humanTakeover(overrideInput) {
      const previousOwner = Object.assign({}, state.mirror.owner);
      state.mirror.owner = { owner: 'human' };
      const handedOff = overrideInput ? normalizeMirrorInput(overrideInput) : Object.assign({}, state.mirror.lastInput);
      state.mirror.lastInput = handedOff;
      const seq = recordMirrorActivity('human', 'human_takeover', formatInputSummary('takeover@tick', state.mirror.playTick, handedOff), state.mirror.agentSelectedEntityId);
      return { seq, previous_owner: previousOwner, handed_off_input: handedOff, tick: state.mirror.playTick, state_hash: state.mirror.playStateHash };
    }

    function humanAct(tick, input, stateHash) {
      if (state.mirror.owner.owner !== 'human') throw new Error('agent currently owns play control; call humanTakeover first');
      return recordPlayTick('human', 'human_play_tick', 'human_tick', tick, input, stateHash, null);
    }

    async function applyHistory(isUndo) {
      const src = isUndo ? state.undoStack : state.redoStack;
      const dst = isUndo ? state.redoStack : state.undoStack;
      if (src.length === 0) return false;
      const resp = rpcCall ? await rpcCall('/api/svc/engine/owo_engine_scene_mutate', isUndo ? { undo: true } : { redo: true }) : null;
      dst.push(JSON.stringify(state.scene));
      state.scene = JSON.parse(src.pop());
      state.revision = resp && typeof resp.revision === 'number' ? resp.revision : state.revision + 1;
      refreshAgentSelection(null);
      const op = isUndo ? 'undo' : 'redo';
      recordMirrorActivity('human', `human_${op}`, `${op}@rev=${state.revision}`, state.mirror.agentSelectedEntityId);
      syncHudSlots(0);
      return true;
    }

    function applyConcurrentMcpSnapshot(snapshot) {
      if (!snapshot || typeof snapshot !== 'object') return false;
      const incomingRev = Math.trunc(Number(snapshot.revision) || 0);
      if (incomingRev < state.revision) return false;
      if (Array.isArray(snapshot.entities)) {
        state.scene.entities = sortEntities(clone(snapshot.entities));
        state.undoStack.length = 0;
        state.redoStack.length = 0;
      }
      state.revision = incomingRev;
      if (state.selectedEntityId && !state.scene.entities.some((e) => e.id === state.selectedEntityId)) {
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
        seq, x_px: Math.trunc(Number(snap.x_px) || 0), y_px: Math.trunc(Number(snap.y_px) || 0),
        width_px: clampInt(snap.width_px, 1, 16384), height_px: clampInt(snap.height_px, 1, 16384),
        backing_scale_milli: clampInt(snap.backing_scale_milli || 2000, 1000, 4000),
        visible: Boolean(snap.visible), mux_frontmost: Boolean(snap.mux_frontmost),
      };
      syncHudSlots(0);
      return true;
    }

    function syncHudSlots(frameUs) {
      const docked = state.viewportPath === 'docked_metal_stage';
      const budget = docked ? FRAME_BUDGET_120HZ_US : FRAME_BUDGET_60HZ_US;
      state.hud[0] = HUD_SCHEMA_VERSION;
      state.hud[3] = state.scene.entities.length;
      state.hud[4] = state.scene.entities.filter((e) => e.enabled).length;
      writeU64(5, 6, BigInt(Math.max(0, state.revision)));
      state.hud[7] = docked ? 120 : 60;
      state.hud[15] = budget;
      if (frameUs > 0) {
        tickCount64 += 1n;
        writeU64(1, 2, tickCount64);
        state.hud[9] = clampInt(frameUs, 0, 0x7fffffff);
        if (state.hud[9] > state.hud[10]) state.hud[10] = state.hud[9];
        if (state.hud[9] > budget && state.hud[11] < 0x7fffffff) state.hud[11] += 1;
      }
      state.hud[12] = Math.trunc((state.stageRect.width_px * state.stageRect.backing_scale_milli) / 1000);
      state.hud[13] = Math.trunc((state.stageRect.height_px * state.stageRect.backing_scale_milli) / 1000);
      state.hud[14] = state.stageRect.backing_scale_milli;
      state.hud[8] = (docked ? (1 << 7) | (1 << 8) : 0) | (state.stageRect.visible ? 1 << 9 : 0) | (state.hud[9] > budget ? 1 << 10 : 0);
      state.hud[16] = computeSceneDigestWord(state.scene);
    }

    const pie = createPieController(() => state.scene, (nextScene) => { state.scene = nextScene; syncHudSlots(0); });
    const approvals = createApprovalQueue();
    syncHudSlots(0);

    return {
      state, pie, approvals, dispatchCommand, applyAgentEdit, releaseToAgent,
      applyAgentPlayTick, humanTakeover, humanAct,
      undo: () => applyHistory(true),
      redo: () => applyHistory(false),
      applyConcurrentMcpSnapshot, applyStageRect, syncHudSlots,
      selectedEntity: () => state.scene.entities.find((e) => e.id === state.selectedEntityId) || null,
    };
  }

  function isApprovalRequiredError(err) {
    if (!err) return false;
    const code = err.code || (err.error && err.error.code) || '';
    return code === 'APPROVAL_REQUIRED' || code === 'ApprovalRequired' ||
      (typeof err.message === 'string' && err.message.includes('APPROVAL_REQUIRED'));
  }

  async function invokeEngineActionWithApproval(action, args, opts) {
    if (typeof action !== 'string' || !VALID_ACTION_RE.test(action)) {
      throw new Error(`invalid engine action: ${String(action)}`);
    }
    const { rpcCall = null, confirmApproval = null, approvals = null, onModalState = null } = opts || {};
    const payload = args && typeof args === 'object' ? Object.assign({}, args) : {};
    if (!rpcCall) return { status: 'executed', result: { action, offline: true } };

    try {
      return { status: 'executed', result: await rpcCall(`/api/svc/engine/owo_engine_${action}`, payload) };
    } catch (err) {
      if (!isApprovalRequiredError(err)) throw err;
      const daemonId = err.approval_id || (err.error && err.error.approval_id) || (err.data && err.data.approval_id) || null;
      const diffLines = [`+ invoke owo_engine_${action} (opt-in prompt-user policy)`];
      const summary = `Confirm OwO Engine action: ${action}`;
      const card = approvals
        ? approvals.stage(action, summary, diffLines, JSON.stringify(payload), daemonId)
        : { approval_id: daemonId || `apr_${action}`, action, scope: `services.engine.${action}`, summary, diff_lines: diffLines, danger: action === 'config_write' };
      if (typeof confirmApproval !== 'function') return { status: 'staged', card };

      if (onModalState) onModalState(card.approval_id);
      try {
        const ok = await confirmApproval({
          title: `Approve owo_engine_${action}`, badge: 'opt-in prompt-user',
          summary: card.summary, scope: card.scope, diffLines: card.diff_lines, danger: card.danger,
        });
        if (ok) {
          await rpcCall('/api/svc/engine/approval.confirm', { approval_id: card.approval_id });
          const result = await rpcCall('/api/svc/engine/command.invoke', {
            command: `engine.${action}`, arguments: payload, approval_token: card.approval_id,
          });
          if (approvals) { approvals.approve(card.approval_id); approvals.consume(card.approval_id, action); }
          return { status: 'approved', card, result };
        }
        await rpcCall('/api/svc/engine/approval.deny', { approval_id: card.approval_id });
        if (approvals) approvals.deny(card.approval_id);
        return { status: 'denied', card };
      } finally {
        if (onModalState) onModalState(null);
      }
    }
  }

  return Object.freeze({
    DEFAULT_TRANSLATE_SNAP_BITS, DEFAULT_ROTATE_SNAP_BAM, DEFAULT_SCALE_SNAP_BITS,
    OWO_THEMES, MODULAR_KIT, raycastPickScene, quantizeGizmoDrag, generatePalette256,
    inspectEntity, buildInspectorCommand, computeSceneHashHex, stepSceneDeterministic,
    createPieController, createReplayScrubber, createApprovalQueue, createDefaultScene,
    createEditorSession, isApprovalRequiredError, invokeEngineActionWithApproval,
  });
});
