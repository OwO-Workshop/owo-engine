//! Layer 2 SxS Rhai (`no_float`) scripting API over the 3-layer cake seam.
//!
//! - Registers pure read-only SxS constants and fixed-point milli helpers on [`ScriptHost`].
//! - Populates immutable [`ScriptQueryView`] snapshots from [`SxsSandboxWorld`].
//! - Parses and safety-clamps Layer 3 typed [`CommandValue`] payloads (`sxs.set_tuning`,
//!   `sxs.set_drivetrain`, `sxs.set_mode`, `sxs.hud_user`, `sxs.bonus_score`) so scripts can
//!   never induce negative suspension lengths, physics faults, or HUD/sim desync.

use std::collections::BTreeMap;

use owo_engine_math::{Angle, Fixed, FxVec3};
use owo_engine_script::{CommandValue, Module, ScriptHost, ScriptQueryViewBuilder};
use owo_engine_sim::{DrivetrainMode, SxsConfig};

use crate::biomes::BiomeId;
use crate::hud::chassis_speed_mm_per_sec;
use crate::sandbox::{SandboxCheckpoint, SandboxMode, SxsPreset, SxsSandboxWorld};
use crate::sim::SxsInput;

/// Canonical `ScriptId` string for the active SxS tuning preset script.
pub const SXS_PRESET_SCRIPT_ID: &str = "sxs.preset";

/// Canonical command kind emitted by Layer 3 scripts to update SxS suspension/drivetrain tuning.
pub const CMD_SET_TUNING: &str = "sxs.set_tuning";
/// Canonical command kind emitted by Layer 3 scripts to switch `2WD / 4WD / DiffLock`.
pub const CMD_SET_DRIVETRAIN: &str = "sxs.set_drivetrain";
/// Canonical command kind emitted by Layer 3 scripts to switch sandbox mode.
pub const CMD_SET_MODE: &str = "sxs.set_mode";
/// Canonical command kind emitted by Layer 3 scripts to write custom HUD user slots (`12..=15`).
pub const CMD_HUD_USER: &str = "sxs.hud_user";
/// Canonical command kind emitted by Layer 3 scripts to award bounded sandbox bonus points.
pub const CMD_BONUS_SCORE: &str = "sxs.bonus_score";
/// Canonical command kind emitted by Layer 3 autonomous driver bot scripts (`driver_bot.rhai`).
pub const CMD_BOT_DRIVE: &str = "sxs.bot_drive";

/// Maximum absolute single-command bonus score delta accepted from a script.
pub const MAX_SCRIPT_BONUS_DELTA: i64 = 10_000;

/// BAM units per integer degree (`floor(2^32 / 360)`).
const BAM_PER_DEG: i64 = 11_930_464;

/// Register the pure, deterministic Layer 2 SxS Rhai API module on `host`.
pub fn register_sxs_rhai_api(host: &mut ScriptHost) {
    let mut module = Module::new();

    // Drivetrain mode discriminants.
    module.set_native_fn("sxs_drivetrain_2wd", || {
        Ok(i64::from(DrivetrainMode::TwoWd.to_u8()))
    });
    module.set_native_fn("sxs_drivetrain_4wd", || {
        Ok(i64::from(DrivetrainMode::FourWd.to_u8()))
    });
    module.set_native_fn("sxs_drivetrain_diff_lock", || {
        Ok(i64::from(DrivetrainMode::DiffLock.to_u8()))
    });

    // Sandbox mode discriminants.
    module.set_native_fn("sxs_mode_free_roam", || {
        Ok(i64::from(SandboxMode::FreeRoam.to_u8()))
    });
    module.set_native_fn("sxs_mode_checkpoint", || {
        Ok(i64::from(SandboxMode::Checkpoint.to_u8()))
    });
    module.set_native_fn("sxs_mode_jump", || Ok(i64::from(SandboxMode::Jump.to_u8())));
    module.set_native_fn("sxs_mode_rock_crawl", || {
        Ok(i64::from(SandboxMode::RockCrawl.to_u8()))
    });

    // Preset discriminants.
    module.set_native_fn("sxs_preset_default", || {
        Ok(i64::from(SxsPreset::Default.to_u8()))
    });
    module.set_native_fn("sxs_preset_rock_crawler", || {
        Ok(i64::from(SxsPreset::RockCrawler.to_u8()))
    });
    module.set_native_fn("sxs_preset_dune_runner", || {
        Ok(i64::from(SxsPreset::DuneRunner.to_u8()))
    });

    // Biome discriminants.
    module.set_native_fn("sxs_biome_red_rock", || {
        Ok(i64::from(BiomeId::RedRockCanyon as u8))
    });
    module.set_native_fn("sxs_biome_desert_dunes", || {
        Ok(i64::from(BiomeId::DesertDunes as u8))
    });
    module.set_native_fn("sxs_biome_alpine_mud", || {
        Ok(i64::from(BiomeId::AlpineMudForest as u8))
    });
    module.set_native_fn("sxs_biome_glacier_ridge", || {
        Ok(i64::from(BiomeId::GlacierRidge as u8))
    });

    // Pure zero-float fixed-point milli-unit constructor (`milli / 1000`).
    module.set_native_fn("sxs_fixed_milli", |milli: i64| {
        let clamped = milli.clamp(i64::from(i32::MIN), i64::from(i32::MAX));
        let narrow = i32::try_from(clamped).unwrap_or(0);
        Ok(Fixed::saturating_from_ratio(narrow, 1_000))
    });

    host.register_global_module(module);
}

/// Populate an immutable [`ScriptQueryViewBuilder`] from committed [`SxsSandboxWorld`] state.
pub fn populate_sxs_query_view(world: &SxsSandboxWorld, b: &mut ScriptQueryViewBuilder) {
    let grounded = world.sxs.wheels.iter().filter(|w| w.grounded != 0).count();
    let max_comp = world
        .sxs
        .wheels
        .iter()
        .map(|w| Fixed::from_bits(w.compression))
        .fold(Fixed::ZERO, Fixed::max);
    let max_comp_milli = i64::from(max_comp.to_bits()).saturating_mul(1_000) >> 16;
    let pos = world.sxs.chassis.position();
    let fwd = world.sxs.chassis.orientation().rotate_vec3(FxVec3::Z);
    let fwd_x_milli = i64::from(fwd.x.to_bits()).saturating_mul(1_000) >> 16;
    let fwd_z_milli = i64::from(fwd.z.to_bits()).saturating_mul(1_000) >> 16;

    b.set_world_fixed("pos_x", pos.x)
        .set_world_fixed("pos_y", pos.y)
        .set_world_fixed("pos_z", pos.z)
        .set_int("pos_x_m", pos.x.to_bits() >> 16)
        .set_int("pos_z_m", pos.z.to_bits() >> 16)
        .set_int("fwd_x_milli", fwd_x_milli)
        .set_int("fwd_z_milli", fwd_z_milli)
        .set_int("speed_mm_s", i64::from(chassis_speed_mm_per_sec(world)))
        .set_int("drivetrain", i64::from(world.sxs.drivetrain_mode))
        .set_int("grounded_wheels", i64::try_from(grounded).unwrap_or(4))
        .set_bool("airborne", world.sandbox.airborne != 0)
        .set_int("biome", i64::from(world.sandbox.active_biome))
        .set_int("mode", i64::from(world.sandbox.mode))
        .set_int("preset", i64::from(world.sandbox.active_preset))
        .set_int("checkpoint_idx", i64::from(world.sandbox.checkpoint_index))
        .set_int(
            "checkpoint_total",
            i64::from(world.sandbox.checkpoint_total),
        )
        .set_int("lap", i64::from(world.sandbox.lap_count))
        .set_int("score", i64::from(world.sandbox.total_score()))
        .set_int("air_ticks", i64::from(world.sandbox.current_air_ticks))
        .set_int("best_jump_mm", i64::from(world.sandbox.best_jump_dist_mm))
        .set_int(
            "rock_gates_cleared",
            i64::from(world.sandbox.rock_gates_cleared),
        )
        .set_int("max_compression_milli", max_comp_milli);
}

/// Populate [`ScriptQueryViewBuilder`] from [`SxsSandboxWorld`] plus the active checkpoint target
/// (`target_x_m`, `target_z_m`, `target_radius_m`) for autonomous waypoint navigation.
pub fn populate_sxs_query_view_with_target(
    world: &SxsSandboxWorld,
    target: Option<SandboxCheckpoint>,
    b: &mut ScriptQueryViewBuilder,
) {
    populate_sxs_query_view(world, b);
    let (tx, tz, tr) = match target {
        Some(cp) => (i64::from(cp.x_m), i64::from(cp.z_m), i64::from(cp.radius_m)),
        None => (0, 0, 0),
    };
    b.set_int("target_x_m", tx)
        .set_int("target_z_m", tz)
        .set_int("target_radius_m", tr);
}

/// Parse and safety-clamp a `"sxs.bot_drive"` command payload into a bounded [`SxsInput`].
///
/// Guarantees `throttle in [-1000, 1000]`, `brake in [0, 1000]`, `steer in [-1000, 1000]`,
/// and `handbrake in {0, 1}` regardless of extreme or malformed script values.
pub fn parse_bot_drive_payload(payload: &BTreeMap<String, CommandValue>) -> SxsInput {
    let throttle = get_int(payload, "throttle")
        .map(|v| i16::try_from(v.clamp(-1_000, 1_000)).unwrap_or(0))
        .unwrap_or(0);
    let brake = get_int(payload, "brake")
        .map(|v| i16::try_from(v.clamp(0, 1_000)).unwrap_or(0))
        .unwrap_or(0);
    let steer = get_int(payload, "steer")
        .map(|v| i16::try_from(v.clamp(-1_000, 1_000)).unwrap_or(0))
        .unwrap_or(0);
    let handbrake = get_int(payload, "handbrake")
        .map(|v| u8::from(v != 0))
        .unwrap_or(0);
    SxsInput {
        throttle,
        brake,
        steer,
        handbrake,
        input_ref_yaw: Angle::ZERO,
    }
}

/// Apply a `"sxs.set_tuning"` command payload to `config`, clamping every numeric field to
/// safe physical bounds so Layer 3 scripts can never cause physics faults or inverted geometry.
/// Returns `true` if any [`SxsConfig`] field was updated.
pub fn apply_sxs_tuning_payload(
    payload: &BTreeMap<String, CommandValue>,
    config: &mut SxsConfig,
) -> bool {
    let mut updated = false;

    if let Some(v) = get_fixed(payload, "rest_length") {
        config.rest_length = v.clamp(Fixed::from_bits(26_214), Fixed::from_bits(58_982));
        updated = true;
    }
    if let Some(v) = get_fixed(payload, "max_compression") {
        let upper = config
            .rest_length
            .saturating_sub(Fixed::from_bits(1_311))
            .max(Fixed::from_bits(19_661));
        config.max_compression = v.clamp(Fixed::from_bits(19_661), upper);
        updated = true;
    } else if config.max_compression >= config.rest_length {
        config.max_compression = config
            .rest_length
            .saturating_sub(Fixed::from_bits(1_311))
            .max(Fixed::from_bits(19_661));
    }

    if let Some(v) = get_fixed(payload, "bump_stop_start") {
        let upper = config
            .max_compression
            .saturating_sub(Fixed::from_bits(1_311))
            .max(Fixed::from_bits(13_107));
        config.bump_stop_start = v.clamp(Fixed::from_bits(13_107), upper);
        updated = true;
    } else if config.bump_stop_start >= config.max_compression {
        config.bump_stop_start = config
            .max_compression
            .saturating_sub(Fixed::from_bits(1_311))
            .max(Fixed::from_bits(13_107));
    }

    if let Some(v) = get_fixed(payload, "spring_stiffness") {
        config.spring_stiffness = v.clamp(Fixed::from_bits(131), Fixed::from_bits(3_277));
        updated = true;
    }
    if let Some(v) = get_fixed(payload, "damper_rate") {
        config.damper_rate = v.clamp(Fixed::from_bits(655), Fixed::from_bits(13_107));
        updated = true;
    }
    if let Some(v) = get_fixed(payload, "bump_stop_stiffness") {
        config.bump_stop_stiffness = v.clamp(Fixed::from_bits(655), Fixed::from_bits(19_661));
        updated = true;
    }
    if let Some(v) = get_fixed(payload, "max_suspension_force") {
        config.max_suspension_force = v.clamp(Fixed::from_bits(1_311), Fixed::from_bits(13_107));
        updated = true;
    }
    if let Some(v) = get_fixed(payload, "front_anti_roll") {
        config.front_anti_roll = v.clamp(Fixed::ZERO, Fixed::from_bits(1_966));
        updated = true;
    }
    if let Some(v) = get_fixed(payload, "rear_anti_roll") {
        config.rear_anti_roll = v.clamp(Fixed::ZERO, Fixed::from_bits(1_966));
        updated = true;
    }
    if let Some(v) = get_fixed(payload, "max_anti_roll_force") {
        config.max_anti_roll_force = v.clamp(Fixed::ZERO, Fixed::from_bits(3_277));
        updated = true;
    }
    if let Some(v) = get_fixed(payload, "max_drive_torque") {
        config.max_drive_torque = v.clamp(Fixed::from_bits(131), Fixed::from_bits(1_966));
        updated = true;
    }
    if let Some(v) = get_fixed(payload, "max_brake_torque") {
        config.max_brake_torque = v.clamp(Fixed::from_bits(131), Fixed::from_bits(2_621));
        updated = true;
    }
    if let Some(v) = get_fixed(payload, "max_wheel_omega") {
        config.max_wheel_omega = v.clamp(Fixed::ONE, Fixed::from_int(10));
        updated = true;
    }
    if let Some(deg) = get_int(payload, "max_steer_angle_deg") {
        let clamped_deg = deg.clamp(10, 45);
        config.max_steer_angle_bam =
            i32::try_from(clamped_deg.saturating_mul(BAM_PER_DEG)).unwrap_or(357_913_941);
        updated = true;
    }
    if let Some(deg) = get_int(payload, "steer_rate_deg") {
        let clamped_deg = deg.clamp(1, 10);
        config.steer_rate_bam =
            i32::try_from(clamped_deg.saturating_mul(BAM_PER_DEG)).unwrap_or(35_791_394);
        updated = true;
    }

    updated
}

#[inline]
pub(crate) fn get_fixed(payload: &BTreeMap<String, CommandValue>, key: &str) -> Option<Fixed> {
    match payload.get(key) {
        Some(CommandValue::Fixed(v)) => Some(*v),
        _ => None,
    }
}

#[inline]
pub(crate) fn get_int(payload: &BTreeMap<String, CommandValue>, key: &str) -> Option<i64> {
    match payload.get(key) {
        Some(CommandValue::Int(v)) => Some(*v),
        _ => None,
    }
}
