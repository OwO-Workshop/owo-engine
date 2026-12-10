//! Active-scene PIE (GAP-06), replay scrubber (GAP-07), agent mirror (GAP-08),
//! raycast pick (GAP-10), kit/artifacts discovery (GAP-11), and approvals (GAP-13).

use std::fs;
use std::path::{Path, PathBuf};

use owo_ctl::{ErrorCode, ErrorObject};
use owo_engine_editor_ir::{
    AgentCameraFocus, BakedInput, IrFixedVec3, IrWorldVec3, PIE_DEFAULT_SNAPSHOT_CAPACITY,
    ReplayScrubber, ValidationContext, baked_input_to_le_bytes, default_modular_kit,
    raycast_pick_scene,
};
use owo_engine_sim::{CORE_PARITY_TICK_RATE_HZ, InputSnapshot, hex_encode_32};
use serde_json::{Map, Value, json};

use crate::control::{DaemonState, to_object_map};
use crate::engine_ops::{req_str, resolve_artifact};
use crate::limits::lock_unpoisoned;
use crate::logging::{LogLevel, fields, log_state_event};

// ---------------------------------------------------------------------------
// GAP-06: Active-Scene PIE Control
// ---------------------------------------------------------------------------

pub(crate) fn op_pie_control(
    args: &Map<String, Value>,
    state: &DaemonState,
) -> Result<Map<String, Value>, ErrorObject> {
    let action = req_str(args, "action")?;
    let mut pie = lock_unpoisoned(&state.pie_session);
    let mut out = Map::new();
    out.insert("action".into(), Value::String(action.to_owned()));

    match action {
        "play" => {
            let scene = lock_unpoisoned(&state.editor_bus).scene().clone();
            let summary = pie
                .start_play(&scene, &ValidationContext::default())
                .map_err(|err| ErrorObject::new(ErrorCode::InvalidParams, err.to_string()))?;
            out.insert(
                "pre_play_state_hash".into(),
                Value::String(hex_encode_32(&summary.pre_play_state_hash)),
            );
            out.insert(
                "map_hash".into(),
                Value::String(hex_encode_32(&summary.map_hash)),
            );
            out.insert("entity_count".into(), Value::from(summary.entity_count));
        }
        "pause" => {
            pie.pause()
                .map_err(|err| ErrorObject::new(ErrorCode::InvalidParams, err.to_string()))?;
        }
        "resume" => {
            pie.resume()
                .map_err(|err| ErrorObject::new(ErrorCode::InvalidParams, err.to_string()))?;
        }
        "step_forward" => {
            let ticks = args.get("ticks").and_then(Value::as_u64).unwrap_or(1);
            let input = parse_baked_input(args);
            for _ in 0..ticks {
                pie.step_forward(input)
                    .map_err(|err| ErrorObject::new(ErrorCode::InvalidParams, err.to_string()))?;
            }
            out.insert("steps".into(), Value::from(ticks));
        }
        "step_backward" => {
            pie.step_backward()
                .map_err(|err| ErrorObject::new(ErrorCode::InvalidParams, err.to_string()))?;
        }
        "stop" => {
            let report = pie
                .stop_and_restore()
                .map_err(|err| ErrorObject::new(ErrorCode::InvalidParams, err.to_string()))?;
            out.insert("restored_tick".into(), Value::from(report.restored_tick));
            out.insert(
                "pre_play_state_hash".into(),
                Value::String(hex_encode_32(&report.pre_play_state_hash)),
            );
            out.insert(
                "restored_state_hash".into(),
                Value::String(hex_encode_32(&report.restored_state_hash)),
            );
            out.insert("exact_match".into(), Value::Bool(report.exact_match));
            out.insert(
                "ticks_elapsed_before_stop".into(),
                Value::from(report.ticks_elapsed_before_stop),
            );
        }
        "status" => {}
        other => {
            return Err(ErrorObject::new(
                ErrorCode::InvalidParams,
                format!("unsupported PIE action `{other}`"),
            ));
        }
    }

    out.insert(
        "mode".into(),
        serde_json::to_value(pie.mode()).unwrap_or(Value::Null),
    );
    out.insert("tick".into(), Value::from(pie.tick()));
    if let Some(sh) = pie.state_hash() {
        out.insert("state_hash".into(), Value::String(hex_encode_32(&sh)));
    }
    if let Some(ch) = pie.chain_hash() {
        out.insert("chain_hash".into(), Value::String(hex_encode_32(&ch)));
    }
    let pie_tick = pie.tick();
    drop(pie);
    if action != "status" {
        let lvl = match action {
            "step_forward" | "step_backward" => LogLevel::Debug,
            _ => LogLevel::Info,
        };
        log_state_event(
            state,
            lvl,
            "engine::pie",
            &format!("pie.{action}"),
            fields([("tick", json!(pie_tick))]),
        );
    }
    Ok(out)
}

fn parse_baked_input(args: &Map<String, Value>) -> BakedInput {
    let move_x = args
        .get("move_x")
        .and_then(Value::as_i64)
        .and_then(|v| i32::try_from(v).ok())
        .unwrap_or(0);
    let move_z = args
        .get("move_z")
        .and_then(Value::as_i64)
        .and_then(|v| i32::try_from(v).ok())
        .unwrap_or(0);
    let input_ref_yaw = args
        .get("input_ref_yaw")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(0);
    let buttons = args
        .get("buttons")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(0);
    BakedInput {
        move_x,
        move_z,
        input_ref_yaw,
        buttons,
    }
}

// ---------------------------------------------------------------------------
// GAP-07: Replay Scrubber (Load / Seek / Edit-and-Re-simulate)
// ---------------------------------------------------------------------------

pub(crate) fn op_replay_scrub(
    args: &Map<String, Value>,
    state: &DaemonState,
) -> Result<Map<String, Value>, ErrorObject> {
    let action = req_str(args, "action")?;
    let mut slot = lock_unpoisoned(&state.replay_scrubber);
    let mut out = Map::new();
    out.insert("action".into(), Value::String(action.to_owned()));

    match action {
        "load" => {
            let ticks = usize::try_from(args.get("ticks").and_then(Value::as_u64).unwrap_or(60))
                .unwrap_or(60);
            let tick_rate_hz = args
                .get("tick_rate_hz")
                .and_then(Value::as_u64)
                .and_then(|v| u16::try_from(v).ok())
                .unwrap_or(CORE_PARITY_TICK_RATE_HZ);
            let scene = lock_unpoisoned(&state.editor_bus).scene().clone();
            let inputs = vec![parse_baked_input(args); ticks];
            let scrubber = ReplayScrubber::from_scene(
                &scene,
                &ValidationContext::default(),
                tick_rate_hz,
                inputs,
                PIE_DEFAULT_SNAPSHOT_CAPACITY,
            )
            .map_err(|err| ErrorObject::new(ErrorCode::InvalidParams, err.to_string()))?;
            out.insert("total_ticks".into(), Value::from(scrubber.total_ticks()));
            out.insert("cursor_tick".into(), Value::from(scrubber.cursor_tick()));
            out.insert(
                "state_hash".into(),
                Value::String(hex_encode_32(&scrubber.state_hash())),
            );
            out.insert(
                "chain_hash".into(),
                Value::String(hex_encode_32(&scrubber.chain_hash())),
            );
            *slot = Some(scrubber);
            drop(slot);
            log_state_event(
                state,
                LogLevel::Info,
                "engine::replay",
                "replay.scrub_loaded",
                fields([
                    ("ticks", json!(ticks)),
                    ("tick_rate_hz", json!(tick_rate_hz)),
                ]),
            );
            Ok(out)
        }
        "seek" => {
            let target_tick = args
                .get("target_tick")
                .and_then(Value::as_u64)
                .ok_or_else(|| {
                    ErrorObject::new(
                        ErrorCode::InvalidParams,
                        "replay_scrub seek requires `target_tick`",
                    )
                })?;
            let scrubber = slot.as_mut().ok_or_else(|| {
                ErrorObject::new(
                    ErrorCode::InvalidParams,
                    "no active replay scrubber; call action=load first",
                )
            })?;
            let res = scrubber
                .seek(target_tick)
                .map_err(|err| ErrorObject::new(ErrorCode::InvalidParams, err.to_string()))?;
            out.insert("tick".into(), Value::from(res.tick));
            out.insert("total_ticks".into(), Value::from(res.total_ticks));
            out.insert("ticks_replayed".into(), Value::from(res.ticks_replayed));
            out.insert(
                "state_hash".into(),
                Value::String(hex_encode_32(&res.state_hash)),
            );
            out.insert(
                "chain_hash".into(),
                Value::String(hex_encode_32(&res.chain_hash)),
            );
            drop(slot);
            log_state_event(
                state,
                LogLevel::Debug,
                "engine::replay",
                "replay.scrub_seeked",
                fields([
                    ("tick", json!(res.tick)),
                    ("ticks_replayed", json!(res.ticks_replayed)),
                ]),
            );
            Ok(out)
        }
        "edit_resim" => {
            let target_tick = args
                .get("target_tick")
                .and_then(Value::as_u64)
                .ok_or_else(|| {
                    ErrorObject::new(
                        ErrorCode::InvalidParams,
                        "replay_scrub edit_resim requires `target_tick`",
                    )
                })?;
            let scrubber = slot.as_mut().ok_or_else(|| {
                ErrorObject::new(
                    ErrorCode::InvalidParams,
                    "no active replay scrubber; call action=load first",
                )
            })?;
            let new_input = parse_baked_input(args);
            let rep = scrubber
                .edit_input_and_resimulate(target_tick, new_input)
                .map_err(|err| ErrorObject::new(ErrorCode::InvalidParams, err.to_string()))?;
            out.insert(
                "edited_tick_index".into(),
                Value::from(rep.edited_tick_index),
            );
            out.insert("total_ticks".into(), Value::from(rep.total_ticks));
            out.insert(
                "state_hash".into(),
                Value::String(hex_encode_32(&rep.final_state_hash)),
            );
            out.insert(
                "chain_hash".into(),
                Value::String(hex_encode_32(&rep.final_chain_hash)),
            );
            out.insert(
                "frame_bytes".into(),
                Value::from(baked_input_to_le_bytes(new_input).len() as u64),
            );
            drop(slot);
            log_state_event(
                state,
                LogLevel::Info,
                "engine::replay",
                "replay.scrub_edited",
                fields([
                    ("edited_tick_index", json!(rep.edited_tick_index)),
                    ("total_ticks", json!(rep.total_ticks)),
                ]),
            );
            Ok(out)
        }
        "status" => {
            if let Some(scrubber) = slot.as_ref() {
                out.insert("loaded".into(), Value::Bool(true));
                out.insert("total_ticks".into(), Value::from(scrubber.total_ticks()));
                out.insert("cursor_tick".into(), Value::from(scrubber.cursor_tick()));
                out.insert(
                    "state_hash".into(),
                    Value::String(hex_encode_32(&scrubber.state_hash())),
                );
                out.insert(
                    "chain_hash".into(),
                    Value::String(hex_encode_32(&scrubber.chain_hash())),
                );
            } else {
                out.insert("loaded".into(), Value::Bool(false));
            }
            Ok(out)
        }
        other => Err(ErrorObject::new(
            ErrorCode::InvalidParams,
            format!("unsupported replay_scrub action `{other}`"),
        )),
    }
}

// ---------------------------------------------------------------------------
// GAP-08: Live Agent Mirror / Takeover
// ---------------------------------------------------------------------------

pub(crate) fn op_mirror_status(state: &DaemonState) -> Result<Map<String, Value>, ErrorObject> {
    let mirror = lock_unpoisoned(&state.mirror);
    let mut out = Map::new();
    out.insert(
        "owner".into(),
        serde_json::to_value(mirror.owner())
            .map_err(|err| ErrorObject::new(ErrorCode::InternalError, err.to_string()))?,
    );
    out.insert("command_seq".into(), Value::from(mirror.command_seq()));
    out.insert(
        "agent_selected_entity".into(),
        mirror
            .agent_selected_entity()
            .map_or(Value::Null, |s| Value::String(s.to_owned())),
    );
    out.insert(
        "agent_camera".into(),
        serde_json::to_value(mirror.agent_camera())
            .map_err(|err| ErrorObject::new(ErrorCode::InternalError, err.to_string()))?,
    );
    out.insert("play_tick".into(), Value::from(mirror.play_tick()));
    out.insert(
        "play_state_hash".into(),
        Value::String(hex_encode_32(&mirror.play_state_hash())),
    );
    let inp = mirror.last_input();
    out.insert(
        "last_input".into(),
        json!({
            "buttons": inp.buttons,
            "move_x": inp.move_x,
            "move_z": inp.move_z,
        }),
    );
    let feed: Vec<Value> = mirror
        .activity_feed()
        .iter()
        .rev()
        .take(32)
        .filter_map(|e| serde_json::to_value(e).ok())
        .collect();
    out.insert("activity_feed".into(), Value::Array(feed));
    Ok(out)
}

pub(crate) fn op_mirror_control(
    args: &Map<String, Value>,
    state: &DaemonState,
) -> Result<Map<String, Value>, ErrorObject> {
    let action = req_str(args, "action")?;
    let mut mirror = lock_unpoisoned(&state.mirror);
    let mut out = Map::new();
    out.insert("action".into(), Value::String(action.to_owned()));

    match action {
        "watch_agent" => {
            let agent_id = args
                .get("agent_id")
                .and_then(Value::as_str)
                .unwrap_or("agent");
            let seq = mirror
                .release_to_agent(agent_id)
                .map_err(|err| ErrorObject::new(ErrorCode::InvalidParams, err.to_string()))?;
            out.insert("seq".into(), Value::from(seq));
            out.insert(
                "owner".into(),
                serde_json::to_value(mirror.owner()).unwrap_or(Value::Null),
            );
        }
        "take_over" => {
            let has_override = args.contains_key("buttons")
                || args.contains_key("move_x")
                || args.contains_key("move_z");
            let override_input = if has_override {
                let buttons = args
                    .get("buttons")
                    .and_then(Value::as_u64)
                    .and_then(|v| u32::try_from(v).ok())
                    .unwrap_or(0);
                let move_x = args
                    .get("move_x")
                    .and_then(Value::as_i64)
                    .and_then(|v| i16::try_from(v).ok())
                    .unwrap_or(0);
                let move_z = args
                    .get("move_z")
                    .and_then(Value::as_i64)
                    .and_then(|v| i16::try_from(v).ok())
                    .unwrap_or(0);
                Some(InputSnapshot::new(buttons, move_x, move_z))
            } else {
                None
            };
            let receipt = mirror.human_takeover(override_input);
            out.insert("seq".into(), Value::from(receipt.seq));
            out.insert(
                "previous_owner".into(),
                serde_json::to_value(&receipt.previous_owner).unwrap_or(Value::Null),
            );
            out.insert(
                "owner".into(),
                serde_json::to_value(mirror.owner()).unwrap_or(Value::Null),
            );
            out.insert("tick".into(), Value::from(receipt.tick));
            out.insert(
                "handed_off_input".into(),
                json!({
                    "buttons": receipt.handed_off_input.buttons,
                    "move_x": receipt.handed_off_input.move_x,
                    "move_z": receipt.handed_off_input.move_z,
                }),
            );
        }
        "set_camera" | "set_selection" => {
            let agent_id = args
                .get("agent_id")
                .and_then(Value::as_str)
                .unwrap_or("agent");
            // Ensure agent owns control temporarily if updating agent camera/selection focus.
            let was_human = matches!(mirror.owner(), owo_engine_editor_ir::ControlOwner::Human);
            if was_human {
                mirror
                    .release_to_agent(agent_id)
                    .map_err(|err| ErrorObject::new(ErrorCode::InvalidParams, err.to_string()))?;
            }
            let prev_cam = mirror.agent_camera().clone();
            let entity_id = args
                .get("entity_id")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .or(prev_cam.entity_id);
            let cam = AgentCameraFocus {
                entity_id: entity_id.clone(),
                position_bits: [
                    args.get("position_x_bits")
                        .and_then(Value::as_i64)
                        .unwrap_or(prev_cam.position_bits[0]),
                    args.get("position_y_bits")
                        .and_then(Value::as_i64)
                        .unwrap_or(prev_cam.position_bits[1]),
                    args.get("position_z_bits")
                        .and_then(Value::as_i64)
                        .unwrap_or(prev_cam.position_bits[2]),
                ],
                yaw_bam: args
                    .get("yaw_bam")
                    .and_then(Value::as_u64)
                    .and_then(|v| u32::try_from(v).ok())
                    .unwrap_or(prev_cam.yaw_bam),
            };
            let tick = mirror.play_tick();
            let last_input = mirror.last_input();
            let hash = mirror.play_state_hash();
            let tick_res =
                mirror.apply_agent_play_tick(agent_id, tick, last_input, hash, Some(cam.clone()));
            if was_human {
                let _ = mirror.human_takeover(None);
            }
            let seq = tick_res
                .map_err(|err| ErrorObject::new(ErrorCode::InvalidParams, err.to_string()))?;
            out.insert("seq".into(), Value::from(seq));
            out.insert(
                "agent_camera".into(),
                serde_json::to_value(&cam).unwrap_or(Value::Null),
            );
            out.insert(
                "selected_entity".into(),
                entity_id.map_or(Value::Null, Value::String),
            );
        }
        other => {
            return Err(ErrorObject::new(
                ErrorCode::InvalidParams,
                format!("unsupported mirror_control action `{other}`"),
            ));
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// GAP-10: Deterministic Integer Raycast Picking
// ---------------------------------------------------------------------------

pub(crate) fn op_viewport_pick(
    args: &Map<String, Value>,
    state: &DaemonState,
) -> Result<Map<String, Value>, ErrorObject> {
    let origin = IrWorldVec3::from_bits(
        args.get("origin_x_bits")
            .and_then(Value::as_i64)
            .unwrap_or(0),
        args.get("origin_y_bits")
            .and_then(Value::as_i64)
            .unwrap_or(0),
        args.get("origin_z_bits")
            .and_then(Value::as_i64)
            .unwrap_or(-5 * 65_536),
    );
    let direction = IrFixedVec3::from_bits(
        args.get("dir_x_bits")
            .and_then(Value::as_i64)
            .and_then(|v| i32::try_from(v).ok())
            .unwrap_or(0),
        args.get("dir_y_bits")
            .and_then(Value::as_i64)
            .and_then(|v| i32::try_from(v).ok())
            .unwrap_or(0),
        args.get("dir_z_bits")
            .and_then(Value::as_i64)
            .and_then(|v| i32::try_from(v).ok())
            .unwrap_or(65_536),
    );

    let ray = owo_engine_editor_ir::IntRay::new(origin, direction);
    let bus = lock_unpoisoned(&state.editor_bus);
    let hit = raycast_pick_scene(bus.scene(), &ray);
    drop(bus);

    let mut out = Map::new();
    let matched = hit.is_some();
    out.insert("matched".into(), Value::Bool(matched));
    log_state_event(
        state,
        LogLevel::Debug,
        "engine::viewport",
        "viewport.pick",
        fields([("matched", json!(matched))]),
    );
    out.insert(
        "hit".into(),
        match hit {
            Some(h) => serde_json::to_value(&h)
                .map_err(|err| ErrorObject::new(ErrorCode::InternalError, err.to_string()))?,
            None => Value::Null,
        },
    );
    Ok(out)
}

// ---------------------------------------------------------------------------
// GAP-11: Kit & Artifacts Discovery
// ---------------------------------------------------------------------------

pub(crate) fn op_kit_list() -> Result<Map<String, Value>, ErrorObject> {
    let items = default_modular_kit();
    let items_val = serde_json::to_value(&items)
        .map_err(|err| ErrorObject::new(ErrorCode::InternalError, err.to_string()))?;
    let mut out = Map::new();
    out.insert("count".into(), Value::from(items.len() as u64));
    out.insert("items".into(), items_val);
    Ok(out)
}

pub(crate) fn op_artifacts_list(
    args: &Map<String, Value>,
    state: &DaemonState,
) -> Result<Map<String, Value>, ErrorObject> {
    let subdir = args.get("subdir").and_then(Value::as_str);
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .and_then(|v| usize::try_from(v).ok())
        .unwrap_or(256)
        .clamp(1, 1_024);

    let canonical_artifacts = fs::canonicalize(&state.dirs.artifacts).map_err(|err| {
        ErrorObject::new(
            ErrorCode::InternalError,
            format!("canonicalize artifacts: {err}"),
        )
    })?;
    let root = match subdir {
        Some(rel) => {
            let resolved = resolve_artifact(&state.dirs, rel)?;
            if resolved.exists() {
                fs::canonicalize(&resolved).map_err(|err| {
                    ErrorObject::new(
                        ErrorCode::InvalidParams,
                        format!("canonicalize subdir: {err}"),
                    )
                })?
            } else {
                resolved
            }
        }
        None => canonical_artifacts.clone(),
    };

    let mut collected: Vec<(String, u64)> = Vec::new();
    if root.exists() && root.is_dir() {
        walk_artifacts_sorted(&canonical_artifacts, &root, &mut collected, limit + 1)?;
    }
    collected.sort_by(|a, b| a.0.cmp(&b.0));
    let truncated = collected.len() > limit;
    collected.truncate(limit);

    let entries: Vec<Value> = collected
        .into_iter()
        .map(|(path, bytes)| json!({ "path": path, "bytes": bytes }))
        .collect();

    let mut out = Map::new();
    out.insert(
        "root_subdir".into(),
        Value::String(subdir.unwrap_or("").to_owned()),
    );
    out.insert("count".into(), Value::from(entries.len() as u64));
    out.insert("truncated".into(), Value::Bool(truncated));
    out.insert("entries".into(), Value::Array(entries));
    Ok(out)
}

fn walk_artifacts_sorted(
    artifacts_root: &Path,
    dir: &Path,
    out: &mut Vec<(String, u64)>,
    cap: usize,
) -> Result<(), ErrorObject> {
    if out.len() >= cap {
        return Ok(());
    }
    let read_dir = fs::read_dir(dir).map_err(|err| {
        ErrorObject::new(
            ErrorCode::InternalError,
            format!("read_dir `{}`: {err}", dir.display()),
        )
    })?;
    let mut children: Vec<PathBuf> = read_dir.filter_map(Result::ok).map(|e| e.path()).collect();
    children.sort();
    for path in children {
        if out.len() >= cap {
            break;
        }
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            walk_artifacts_sorted(artifacts_root, &path, out, cap)?;
        } else if meta.is_file() {
            let rel = path
                .strip_prefix(artifacts_root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            out.push((rel, meta.len()));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// GAP-13: Approval List & Deny (Agent/CLI Surface; Confirm stays human-only)
// ---------------------------------------------------------------------------

pub(crate) fn op_approval_list(state: &DaemonState) -> Result<Map<String, Value>, ErrorObject> {
    let cards = state.approvals.list();
    let cards_val = serde_json::to_value(&cards)
        .map_err(|err| ErrorObject::new(ErrorCode::InternalError, err.to_string()))?;
    let mut out = Map::new();
    out.insert("count".into(), Value::from(cards.len() as u64));
    out.insert("approvals".into(), cards_val);
    Ok(out)
}

pub(crate) fn op_approval_deny(
    args: &Map<String, Value>,
    state: &DaemonState,
) -> Result<Map<String, Value>, ErrorObject> {
    let approval_id = req_str(args, "approval_id")?;
    let card = state.approvals.deny(approval_id)?;
    let mut out = to_object_map(&card)?;
    out.insert("denied".into(), Value::Bool(true));
    Ok(out)
}
