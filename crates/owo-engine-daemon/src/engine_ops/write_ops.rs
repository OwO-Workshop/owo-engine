//! Tier 2 (Workspace Write) `engine.*` handlers: scene mutation, palette/mesh/audio generation, bot tape recording.

use owo_ctl::{ErrorCode, ErrorObject};
use owo_engine_asset::DEFAULT_MAX_PROP_TRIS;
use owo_engine_audio::{
    AudioRecipe, DEFAULT_SAMPLE_RATE, RecipeLimits, SfxrRecipe, Waveform, compile_recipe,
};
use owo_engine_editor_ir::EditorCommand;
use owo_engine_sim::{
    CORE_PARITY_MAP_HASH, CORE_PARITY_SEED, CORE_PARITY_TICK_RATE_HZ, hex_encode_32,
    record_core_parity_tape, verify_core_parity_tape,
};
use serde_json::{Map, Value, json};

use crate::control::DaemonState;
use crate::limits::{bytes_digest_hex, lock_unpoisoned};

use super::io_helpers::{
    read_bounded_utf8, req_str, resolve_artifact, resolve_scoped_artifact,
    validate_safe_identifier, write_artifact_bytes,
};
use super::read_ops::DEFAULT_SIM_TICKS;

// ---------------------------------------------------------------------------
// Tier 2: Workspace Write
// ---------------------------------------------------------------------------

pub(super) fn op_scene_mutate(
    args: &Map<String, Value>,
    state: &DaemonState,
) -> Result<Map<String, Value>, ErrorObject> {
    let want_undo = args.get("undo").and_then(Value::as_bool).unwrap_or(false);
    let want_redo = args.get("redo").and_then(Value::as_bool).unwrap_or(false);
    let cmd_val = args.get("command");

    let mode_count =
        usize::from(want_undo) + usize::from(want_redo) + usize::from(cmd_val.is_some());
    if mode_count != 1 {
        return Err(ErrorObject::new(
            ErrorCode::InvalidParams,
            "scene_mutate requires exactly one of `command`, `undo: true`, or `redo: true`",
        ));
    }

    let mut bus = lock_unpoisoned(&state.editor_bus);
    let event = if want_undo {
        bus.undo().map_err(|err| {
            ErrorObject::new(
                ErrorCode::InvalidParams,
                format!("scene undo failed: {err}"),
            )
        })?
    } else if want_redo {
        bus.redo().map_err(|err| {
            ErrorObject::new(
                ErrorCode::InvalidParams,
                format!("scene redo failed: {err}"),
            )
        })?
    } else if let Some(raw_cmd) = cmd_val {
        let parsed_cmd: EditorCommand = serde_json::from_value(raw_cmd.clone()).map_err(|err| {
            ErrorObject::new(
                ErrorCode::InvalidParams,
                format!("invalid EditorCommand JSON: {err}"),
            )
        })?;
        bus.apply(parsed_cmd).map_err(|err| {
            ErrorObject::new(
                ErrorCode::InvalidParams,
                format!("scene mutation rejected: {err}"),
            )
        })?
    } else {
        return Err(ErrorObject::new(
            ErrorCode::InvalidParams,
            "missing scene_mutate operation",
        ));
    };

    let event_json = serde_json::to_value(&event)
        .map_err(|err| ErrorObject::new(ErrorCode::InternalError, err.to_string()))?;

    let mut out = Map::new();
    out.insert("revision".into(), Value::from(bus.undo_len() as u64));
    out.insert("undo_depth".into(), Value::from(bus.undo_len() as u64));
    out.insert("redo_depth".into(), Value::from(bus.redo_len() as u64));
    out.insert(
        "entity_count".into(),
        Value::from(bus.scene().entities.len() as u64),
    );
    out.insert("event".into(), event_json);
    Ok(out)
}

pub(super) fn op_palette_generate(
    args: &Map<String, Value>,
    state: &DaemonState,
) -> Result<Map<String, Value>, ErrorObject> {
    let name = req_str(args, "name")?;
    validate_safe_identifier(name, "name")?;
    let seed = args.get("seed").and_then(Value::as_u64).unwrap_or(0);
    let theme = args.get("theme").and_then(Value::as_str).unwrap_or("retro");
    let default_rel = format!("palettes/{name}.json");
    let rel_out = args
        .get("output_path")
        .and_then(Value::as_str)
        .unwrap_or(&default_rel);
    let dest = resolve_scoped_artifact(&state.dirs, rel_out, "palettes")?;

    let (base_r, base_g, base_b): (u8, u8, u8) = match theme {
        "canyon" => (176, 84, 52),
        "dunes" => (214, 178, 108),
        "alpine" => (56, 112, 68),
        "glacier" => (132, 184, 218),
        _ => (96, 118, 148),
    };

    let mut prng = seed ^ 0xA5A5_5A5A_1234_5678;
    let mut entries = Vec::with_capacity(256);
    for idx in 0u32..256u32 {
        prng = prng
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        let jitter = ((prng >> 56) & 0x1F) as u8;
        let ramp = (idx & 0xFF) as u8;
        let r = base_r.saturating_add(ramp / 4).wrapping_add(jitter);
        let g = base_g.saturating_add(ramp / 5).wrapping_add(jitter / 2);
        let b = base_b.saturating_add(ramp / 6).wrapping_add(jitter / 3);
        entries.push(json!([r, g, b, 255u8]));
    }

    let doc = json!({
        "schema_version": 1,
        "name": name,
        "theme": theme,
        "seed": seed,
        "entries": entries,
    });
    let bytes = serde_json::to_vec_pretty(&doc)
        .map_err(|err| ErrorObject::new(ErrorCode::InternalError, err.to_string()))?;
    write_artifact_bytes(&dest, &bytes, 0o600)?;

    let mut out = Map::new();
    out.insert("name".into(), Value::String(name.to_owned()));
    out.insert("theme".into(), Value::String(theme.to_owned()));
    out.insert("entries".into(), Value::from(256u64));
    out.insert("output_path".into(), Value::String(rel_out.to_owned()));
    out.insert("digest".into(), Value::String(bytes_digest_hex(&bytes)));
    Ok(out)
}

pub(super) fn op_mesh_generate(
    args: &Map<String, Value>,
    state: &DaemonState,
) -> Result<Map<String, Value>, ErrorObject> {
    let name = req_str(args, "name")?;
    validate_safe_identifier(name, "name")?;
    let primitive = req_str(args, "primitive")?;
    let scale_mm = args
        .get("scale_mm")
        .and_then(Value::as_u64)
        .unwrap_or(1_000);
    let default_rel = format!("meshes/{name}.json");
    let rel_out = args
        .get("output_path")
        .and_then(Value::as_str)
        .unwrap_or(&default_rel);
    let dest = resolve_scoped_artifact(&state.dirs, rel_out, "meshes")?;

    let half = i64::try_from(scale_mm / 2).unwrap_or(500);
    let (vertices, indices): (Vec<[i64; 3]>, Vec<[u16; 3]>) = match primitive {
        "box" => (
            vec![
                [-half, -half, -half],
                [half, -half, -half],
                [half, half, -half],
                [-half, half, -half],
                [-half, -half, half],
                [half, -half, half],
                [half, half, half],
                [-half, half, half],
            ],
            vec![
                [0, 1, 2],
                [0, 2, 3],
                [4, 6, 5],
                [4, 7, 6],
                [0, 4, 5],
                [0, 5, 1],
                [2, 6, 7],
                [2, 7, 3],
                [0, 3, 7],
                [0, 7, 4],
                [1, 5, 6],
                [1, 6, 2],
            ],
        ),
        "ramp" => (
            vec![
                [-half, 0, -half],
                [half, 0, -half],
                [half, 0, half],
                [-half, 0, half],
                [-half, half, half],
                [half, half, half],
            ],
            vec![
                [0, 1, 2],
                [0, 2, 3],
                [0, 5, 1],
                [0, 4, 5],
                [3, 2, 5],
                [3, 5, 4],
                [0, 3, 4],
                [1, 5, 2],
            ],
        ),
        "pyramid" => (
            vec![
                [-half, 0, -half],
                [half, 0, -half],
                [half, 0, half],
                [-half, 0, half],
                [0, scale_mm as i64, 0],
            ],
            vec![
                [0, 1, 2],
                [0, 2, 3],
                [0, 4, 1],
                [1, 4, 2],
                [2, 4, 3],
                [3, 4, 0],
            ],
        ),
        "pillar" => (
            vec![
                [-half / 2, 0, -half / 2],
                [half / 2, 0, -half / 2],
                [half / 2, 0, half / 2],
                [-half / 2, 0, half / 2],
                [-half / 2, scale_mm as i64, -half / 2],
                [half / 2, scale_mm as i64, -half / 2],
                [half / 2, scale_mm as i64, half / 2],
                [-half / 2, scale_mm as i64, half / 2],
            ],
            vec![
                [0, 1, 2],
                [0, 2, 3],
                [4, 6, 5],
                [4, 7, 6],
                [0, 4, 5],
                [0, 5, 1],
                [1, 5, 6],
                [1, 6, 2],
                [2, 6, 7],
                [2, 7, 3],
                [3, 7, 4],
                [3, 4, 0],
            ],
        ),
        other => {
            return Err(ErrorObject::new(
                ErrorCode::InvalidParams,
                format!("unsupported mesh primitive `{other}`"),
            ));
        }
    };

    let tri_count = u32::try_from(indices.len()).unwrap_or(u32::MAX);
    let within_budget = tri_count <= DEFAULT_MAX_PROP_TRIS;

    let doc = json!({
        "schema_version": 1,
        "name": name,
        "primitive": primitive,
        "scale_mm": scale_mm,
        "vertices_mm": vertices,
        "triangles": indices,
        "within_budget": within_budget,
    });
    let bytes = serde_json::to_vec_pretty(&doc)
        .map_err(|err| ErrorObject::new(ErrorCode::InternalError, err.to_string()))?;
    write_artifact_bytes(&dest, &bytes, 0o600)?;

    let mut out = Map::new();
    out.insert("name".into(), Value::String(name.to_owned()));
    out.insert("primitive".into(), Value::String(primitive.to_owned()));
    out.insert("vertex_count".into(), Value::from(vertices.len() as u64));
    out.insert("triangle_count".into(), Value::from(tri_count));
    out.insert("within_budget".into(), Value::Bool(within_budget));
    out.insert("output_path".into(), Value::String(rel_out.to_owned()));
    out.insert("digest".into(), Value::String(bytes_digest_hex(&bytes)));
    Ok(out)
}

pub(super) fn op_audio_generate(
    args: &Map<String, Value>,
    state: &DaemonState,
) -> Result<Map<String, Value>, ErrorObject> {
    let name = req_str(args, "name")?;
    validate_safe_identifier(name, "name")?;
    let preset = req_str(args, "preset")?;
    let seed = args.get("seed").and_then(Value::as_u64).unwrap_or(0);
    let duration_ms = args
        .get("duration_ms")
        .and_then(Value::as_u64)
        .unwrap_or(250);
    let default_rel = format!("audio/{name}.sfxr.json");
    let rel_out = args
        .get("output_path")
        .and_then(Value::as_str)
        .unwrap_or(&default_rel);
    let dest = resolve_scoped_artifact(&state.dirs, rel_out, "audio")?;

    let (waveform_name, waveform, base_freq_hz, decay_ms): (&str, Waveform, u32, u32) = match preset
    {
        "engine_idle" => ("sawtooth", Waveform::Sawtooth, 72, 240),
        "jump" => ("square", Waveform::Square, 320, 180),
        "impact" => ("noise", Waveform::Noise, 110, 140),
        "ui_click" => ("triangle", Waveform::Triangle, 880, 45),
        "skid" => ("noise", Waveform::Noise, 640, 300),
        other => {
            return Err(ErrorObject::new(
                ErrorCode::InvalidParams,
                format!("unsupported audio preset `{other}`"),
            ));
        }
    };

    let dur_u32 = u32::try_from(duration_ms).unwrap_or(250).max(20);
    let sustain_ms = dur_u32 / 3;
    let eff_decay_ms = dur_u32.saturating_sub(sustain_ms).max(10);
    let sfxr: SfxrRecipe = serde_json::from_value(json!({
        "waveform": waveform,
        "sample_rate": DEFAULT_SAMPLE_RATE,
        "seed": seed.max(1),
        "base_freq_hz": base_freq_hz as f32,
        "sustain_ms": sustain_ms,
        "decay_ms": eff_decay_ms,
    }))
    .map_err(|err| ErrorObject::new(ErrorCode::InternalError, format!("sfxr recipe: {err}")))?;
    let recipe = AudioRecipe::Sfxr(sfxr);
    let pcm = compile_recipe(&recipe, RecipeLimits::default()).map_err(|err| {
        ErrorObject::new(
            ErrorCode::InternalError,
            format!("owo-engine-audio synthesis failed: {err}"),
        )
    })?;
    let pcm_hash = pcm.blake3_hash().to_hex();
    let recipe_json = serde_json::to_value(&recipe)
        .map_err(|err| ErrorObject::new(ErrorCode::InternalError, err.to_string()))?;

    let bytes = if rel_out.ends_with(".wav") {
        encode_mono_pcm16_wav(pcm.sample_rate, &pcm.samples)
    } else {
        let doc = json!({
            "schema_version": 1,
            "name": name,
            "preset": preset,
            "seed": seed,
            "duration_ms": duration_ms,
            "waveform": waveform_name,
            "base_freq_hz": base_freq_hz,
            "decay_ms": decay_ms,
            "recipe": recipe_json,
            "synthesized": true,
            "sample_rate": pcm.sample_rate,
            "sample_count": pcm.samples.len() as u64,
            "pcm_hash": pcm_hash,
        });
        serde_json::to_vec_pretty(&doc)
            .map_err(|err| ErrorObject::new(ErrorCode::InternalError, err.to_string()))?
    };
    write_artifact_bytes(&dest, &bytes, 0o600)?;

    let mut out = Map::new();
    out.insert("name".into(), Value::String(name.to_owned()));
    out.insert("preset".into(), Value::String(preset.to_owned()));
    out.insert("seed".into(), Value::from(seed));
    out.insert("duration_ms".into(), Value::from(duration_ms));
    out.insert("sample_rate".into(), Value::from(pcm.sample_rate));
    out.insert("sample_count".into(), Value::from(pcm.samples.len() as u64));
    out.insert("pcm_hash".into(), Value::String(pcm_hash));
    out.insert("output_path".into(), Value::String(rel_out.to_owned()));
    out.insert("digest".into(), Value::String(bytes_digest_hex(&bytes)));
    Ok(out)
}

fn encode_mono_pcm16_wav(sample_rate: u32, samples: &[i16]) -> Vec<u8> {
    let data_bytes = u32::try_from(samples.len().saturating_mul(2)).unwrap_or(u32::MAX);
    let riff_size = 36u32.saturating_add(data_bytes);
    let byte_rate = sample_rate.saturating_mul(2);
    let mut out = Vec::with_capacity(44 + samples.len() * 2);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes()); // PCM chunk size
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM format
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes()); // block align
    out.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    for &s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

pub(super) fn op_tape_record_bot(
    args: &Map<String, Value>,
    state: &DaemonState,
) -> Result<Map<String, Value>, ErrorObject> {
    let name = req_str(args, "name")?;
    validate_safe_identifier(name, "name")?;
    let seed = args
        .get("seed")
        .and_then(Value::as_u64)
        .unwrap_or(CORE_PARITY_SEED);
    let ticks = args
        .get("ticks")
        .and_then(Value::as_u64)
        .unwrap_or(DEFAULT_SIM_TICKS);
    let tick_rate_hz = args
        .get("tick_rate_hz")
        .and_then(Value::as_u64)
        .and_then(|v| u16::try_from(v).ok())
        .unwrap_or(CORE_PARITY_TICK_RATE_HZ);
    let default_rel = format!("tapes/{name}.tape");
    let rel_out = args
        .get("output_path")
        .and_then(Value::as_str)
        .unwrap_or(&default_rel);
    let dest = resolve_scoped_artifact(&state.dirs, rel_out, "tapes")?;

    let script_path = args.get("script_path").and_then(Value::as_str);
    let script_source = args.get("script_source").and_then(Value::as_str);
    let resolved_script = match (script_source, script_path) {
        (Some(_), Some(_)) => {
            return Err(ErrorObject::new(
                ErrorCode::InvalidParams,
                "provide either `script_path` or `script_source`, not both",
            ));
        }
        (Some(src), None) => Some(src.to_owned()),
        (None, Some(rel_script)) => {
            let resolved = resolve_artifact(&state.dirs, rel_script)?;
            Some(read_bounded_utf8(&resolved, 64 * 1024)?)
        }
        (None, None) => None,
    };

    let (tape, state_hash, chain_hash, bot_script_used, rhai_ops, rhai_commands) =
        if let Some(src) = resolved_script.as_deref() {
            let res = crate::parity_ops::record_rhai_bot_tape(
                src,
                seed,
                CORE_PARITY_MAP_HASH,
                tick_rate_hz,
                ticks,
                state,
            )?;
            (
                res.tape,
                res.state_hash,
                res.chain_hash,
                true,
                res.total_ops,
                res.total_commands,
            )
        } else {
            let tape = record_core_parity_tape(seed, CORE_PARITY_MAP_HASH, tick_rate_hz, ticks)
                .map_err(|err| {
                    ErrorObject::new(
                        ErrorCode::InternalError,
                        format!("tape_record_bot failed: {err}"),
                    )
                })?;
            let report = verify_core_parity_tape(&tape).map_err(|err| {
                ErrorObject::new(
                    ErrorCode::InternalError,
                    format!("tape_record_bot verify failed: {err}"),
                )
            })?;
            (
                tape,
                report.final_state_hash,
                report.final_chain_hash,
                false,
                0,
                0,
            )
        };

    let encoded = tape.encode().map_err(|err| {
        ErrorObject::new(
            ErrorCode::InternalError,
            format!("tape encode failed: {err}"),
        )
    })?;
    write_artifact_bytes(&dest, &encoded, 0o600)?;

    let mut out = Map::new();
    out.insert("name".into(), Value::String(name.to_owned()));
    out.insert("seed".into(), Value::from(seed));
    out.insert("ticks".into(), Value::from(ticks));
    out.insert("tick_rate_hz".into(), Value::from(tick_rate_hz));
    out.insert("bot_script".into(), Value::Bool(bot_script_used));
    if bot_script_used {
        out.insert("rhai_ops".into(), Value::from(rhai_ops));
        out.insert("rhai_commands".into(), Value::from(rhai_commands));
    }
    out.insert(
        "state_hash".into(),
        Value::String(hex_encode_32(&state_hash)),
    );
    out.insert(
        "chain_hash".into(),
        Value::String(hex_encode_32(&chain_hash)),
    );
    out.insert("tape_bytes".into(), Value::from(encoded.len() as u64));
    out.insert("output_path".into(), Value::String(rel_out.to_owned()));
    Ok(out)
}
