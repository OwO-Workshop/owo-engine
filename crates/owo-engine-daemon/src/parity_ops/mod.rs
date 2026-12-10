//! CTRL-07 100% agent-user action parity handlers (`GAP-01..GAP-15`):
//! - Scene IR `.ron`/`.toml` load & save (`EditorBus` + `atomic_reload_scene`)
//! - Sandboxed `no_float` Rhai scripting (`ScriptHost`, `ScriptRuntime`, `FileHotReloader`,
//!   `ProcgenRunner`, `BotRunner`)
//! - `.lpak` asset baker & inspector (`bake_project`, `extract_sim_colliders_from_glb`, `LpakArchive`)
//! - `JobPool` lifecycle (`submit`, `status`, `list`, `cancel`) & Blender argv bridge
//! - `WorkspaceWatcher` live status & atomic reload
//! - Active-scene PIE (`PieSession`), Replay Scrubber (`ReplayScrubber`), Live Agent Mirror
//!   (`AgentMirrorSession`), Raycast Pick (`raycast_pick_scene`), Kit & Artifacts discovery,
//!   and Approval list/deny.

mod assets_jobs;
mod scene_script;
mod session_ops;

pub(crate) use assets_jobs::{
    op_asset_bake, op_asset_inspect, op_blender_export, op_job_cancel, op_job_list, op_job_status,
    op_job_submit, op_watcher_reload, op_watcher_status,
};
pub(crate) use scene_script::{
    op_scene_load, op_scene_save, op_script_compile, op_script_hot_reload, op_script_run,
    record_rhai_bot_tape,
};
pub(crate) use session_ops::{
    op_approval_deny, op_approval_list, op_artifacts_list, op_kit_list, op_mirror_control,
    op_mirror_status, op_pie_control, op_replay_scrub, op_viewport_pick,
};
