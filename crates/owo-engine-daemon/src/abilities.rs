//! Canonical `owo-ctl/v1` `AbilityManifest` for OwO Engine (`service_id = "engine"`).

use owo_ctl::{AbilityManifest, CommandSpec, EventSpec, RiskTier, SurfaceSpec};
use serde_json::{Map, Value, json};

/// Canonical OwO Engine service identifier (`share/owo/components/engine.json`).
pub const ENGINE_SERVICE_ID: &str = "engine";

fn empty_object_schema() -> Map<String, Value> {
    let mut map = Map::new();
    map.insert("type".into(), Value::String("object".into()));
    map.insert("additionalProperties".into(), Value::Bool(false));
    map
}

fn open_object_schema() -> Map<String, Value> {
    let mut map = Map::new();
    map.insert("type".into(), Value::String("object".into()));
    map
}

fn cmd(
    name: &str,
    description: &str,
    input_schema: Map<String, Value>,
    risk_tier: RiskTier,
    requires_approval: bool,
) -> CommandSpec {
    CommandSpec {
        name: name.to_owned(),
        description: description.to_owned(),
        input_schema,
        output_schema: open_object_schema(),
        risk_tier,
        requires_approval,
    }
}

/// Builds the normative `engine` `AbilityManifest` aligned with `.owo-spec/products/owo-engine.md` §5
/// and `share/owo/components/engine.json`.
#[must_use]
pub fn engine_ability_manifest() -> AbilityManifest {
    let path_arg_schema = {
        let mut props = Map::new();
        props.insert("path".into(), json!({ "type": "string", "minLength": 1 }));
        let mut schema = Map::new();
        schema.insert("type".into(), Value::String("object".into()));
        schema.insert("properties".into(), Value::Object(props));
        schema.insert("additionalProperties".into(), Value::Bool(false));
        schema
    };

    let commands = vec![
        // Core daemon control-plane commands (live in CTRL-01)
        cmd(
            "engine.health",
            "Return live OwO Engine daemon health, Zone B1 status, and subsystems.",
            empty_object_schema(),
            RiskTier::ReadOnly,
            false,
        ),
        cmd(
            "engine.version",
            "Return OwO Engine daemon and protocol version metadata.",
            empty_object_schema(),
            RiskTier::ReadOnly,
            false,
        ),
        cmd(
            "engine.config_get",
            "Return validated non-secret ~/.config/owo/engine.toml configuration.",
            empty_object_schema(),
            RiskTier::ReadOnly,
            false,
        ),
        // Read-only engine & agent-play commands (3-surface parity)
        cmd(
            "engine.scene_query",
            "Inspect Scene IR entities and hierarchy.",
            open_object_schema(),
            RiskTier::ReadOnly,
            false,
        ),
        cmd(
            "engine.entity_inspect",
            "Inspect a single entity's fixed-point components.",
            open_object_schema(),
            RiskTier::ReadOnly,
            false,
        ),
        cmd(
            "engine.level_validate",
            "Validate level grounding, static colliders, and PS1/N64 budgets.",
            path_arg_schema.clone(),
            RiskTier::ReadOnly,
            false,
        ),
        cmd(
            "engine.sim_run",
            "Execute a deterministic headless fixed-point simulation run.",
            open_object_schema(),
            RiskTier::ReadOnly,
            false,
        ),
        cmd(
            "engine.replay_verify",
            "Verify a deterministic .tape replay against expected state_hash/chain_hash.",
            path_arg_schema.clone(),
            RiskTier::ReadOnly,
            false,
        ),
        cmd(
            "engine.replay_bisect",
            "Bisect replay divergence in O(log N) steps.",
            open_object_schema(),
            RiskTier::ReadOnly,
            false,
        ),
        cmd(
            "engine.viewport_capture",
            "Capture a deterministic offscreen viewport frame.",
            open_object_schema(),
            RiskTier::ReadOnly,
            false,
        ),
        cmd(
            "engine.telemetry_summary",
            "Summarize opt-in local JSONL performance telemetry.",
            empty_object_schema(),
            RiskTier::ReadOnly,
            false,
        ),
        cmd(
            "engine.play_session_start",
            "Start a live-watchable deterministic play session.",
            open_object_schema(),
            RiskTier::ReadOnly,
            false,
        ),
        cmd(
            "engine.play_observe",
            "Observe current play session state and viewport.",
            open_object_schema(),
            RiskTier::ReadOnly,
            false,
        ),
        cmd(
            "engine.play_act",
            "Submit canonical InputSnapshot actions to an active play session.",
            open_object_schema(),
            RiskTier::ReadOnly,
            false,
        ),
        cmd(
            "engine.play_rewind",
            "Rewind or branch an active play session via snapshot ring buffer.",
            open_object_schema(),
            RiskTier::ReadOnly,
            false,
        ),
        // Workspace write commands
        cmd(
            "engine.scene_mutate",
            "Apply an undoable EditorCommand batch to the active Scene IR.",
            open_object_schema(),
            RiskTier::Write,
            false,
        ),
        cmd(
            "engine.palette_generate",
            "Generate a 256-entry 1D palette LUT.",
            open_object_schema(),
            RiskTier::Write,
            false,
        ),
        cmd(
            "engine.mesh_generate",
            "Generate a low-poly procedural mesh within PS1/N64 budgets.",
            open_object_schema(),
            RiskTier::Write,
            false,
        ),
        cmd(
            "engine.audio_generate",
            "Generate a procedural audio patch.",
            open_object_schema(),
            RiskTier::Write,
            false,
        ),
        cmd(
            "engine.tape_record_bot",
            "Record a deterministic bot .tape replay.",
            open_object_schema(),
            RiskTier::Write,
            false,
        ),
        // Pillar 5 prompt-user privileged commands (always require Micro-Approval Card)
        cmd(
            "engine.baseline_update",
            "Stage a human-confirmed Micro-Approval Card to update golden visual/sim baselines.",
            open_object_schema(),
            RiskTier::Privileged,
            true,
        ),
        cmd(
            "engine.build_publish_wasm",
            "Stage a human-confirmed Micro-Approval Card to publish a wasm32 web bundle.",
            path_arg_schema,
            RiskTier::Privileged,
            true,
        ),
        cmd(
            "engine.config_write",
            "Stage a human-confirmed Micro-Approval Card to modify ~/.config/owo/engine.toml.",
            open_object_schema(),
            RiskTier::Privileged,
            true,
        ),
    ];

    let events = vec![
        EventSpec {
            topic: "engine.health.changed".into(),
            description: "Emitted when OwO Engine daemon health transitions.".into(),
            payload_schema: None,
        },
        EventSpec {
            topic: "engine.job.state".into(),
            description: "Emitted when a bounded background bake/build job changes state.".into(),
            payload_schema: None,
        },
        EventSpec {
            topic: "engine.editor.event".into(),
            description: "Debounced workspace reload and EditorEvent broadcast (<= 4 KiB).".into(),
            payload_schema: None,
        },
        EventSpec {
            topic: "engine.play.tick".into(),
            description: "Metadata-only play session tick notification (<= 4 KiB).".into(),
            payload_schema: None,
        },
    ];

    let surfaces = vec![SurfaceSpec {
        surface: "engine".into(),
        path: None,
        title: "OwO Engine".into(),
        description:
            "Deterministic low-poly 3D game engine, scene editor, replay scrubber, and live watchable agent play."
                .into(),
    }];

    AbilityManifest {
        commands,
        events,
        surfaces,
    }
}

/// Returns `true` if `command` is a Pillar 5 privileged action requiring explicit human approval.
#[must_use]
pub fn command_requires_approval(command: &str) -> bool {
    matches!(
        command,
        "engine.baseline_update" | "engine.build_publish_wasm" | "engine.config_write"
    )
}
