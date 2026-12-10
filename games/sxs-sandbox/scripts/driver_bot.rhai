// SxS / UTV Layer 3 Rhai (no_float) autonomous driver bot: 4-Biome Loop Driver.
// Pure integer steering/throttle controller using chassis forward vector and checkpoint
// target coordinates from ScriptQueryView. Emits bounded `sxs.bot_drive` commands and
// biome-adaptive drivetrain switches with zero floating-point arithmetic.

fn on_init(q, cmds) {
    cmds.emit("sxs.set_tuning", #{
        preset_id: sxs_preset_dune_runner(),
        drivetrain: sxs_drivetrain_4wd(),
        rest_length: sxs_fixed_milli(650),
        max_compression: sxs_fixed_milli(590),
        bump_stop_start: sxs_fixed_milli(470),
        spring_stiffness: sxs_fixed_milli(12),
        damper_rate: sxs_fixed_milli(58),
        bump_stop_stiffness: sxs_fixed_milli(100),
        max_suspension_force: sxs_fixed_milli(74),
        front_anti_roll: sxs_fixed_milli(6),
        rear_anti_roll: sxs_fixed_milli(6),
        max_anti_roll_force: sxs_fixed_milli(18),
        max_drive_torque: sxs_fixed_milli(9),
        max_brake_torque: sxs_fixed_milli(10),
        max_wheel_omega: sxs_fixed_milli(3500),
        max_steer_angle_deg: 36,
        steer_rate_deg: 6
    });
    cmds.emit("sxs.hud_user", #{
        slot: 12,
        value: 505
    });
}

fn on_tick(q, cmds) {
    let px = q.get_int("pos_x_m");
    let pz = q.get_int("pos_z_m");
    let tx = q.get_int("target_x_m");
    let tz = q.get_int("target_z_m");
    let fx = q.get_int("fwd_x_milli");
    let fz = q.get_int("fwd_z_milli");
    let speed = q.get_int("speed_mm_s");
    let biome = q.get_int("biome");

    let dx = tx - px;
    let dz = tz - pz;

    // Signed cross product in milli-meters: positive => target lies to the +steer side.
    let cross = fz * dx - fx * dz;
    // Signed dot product in milli-meters: positive => target lies ahead.
    let dot = fx * dx + fz * dz;

    let abs_dx = if dx < 0 { -dx } else { dx };
    let abs_dz = if dz < 0 { -dz } else { dz };
    let manhattan = abs_dx + abs_dz;
    let denom = if manhattan < 4 { 4 } else { manhattan };

    let steer = 0;
    if dot < 0 {
        // Target is behind us: apply full lock in the turn direction to execute hairpin cleanly.
        steer = if cross >= 0 { 1000 } else { -1000 };
    } else {
        // Proportional steering scaled to [-1000, 1000].
        let raw_steer = (cross * 2) / denom;
        steer = if raw_steer > 1000 {
            1000
        } else if raw_steer < -1000 {
            -1000
        } else {
            raw_steer
        };
    }

    let abs_steer = if steer < 0 { -steer } else { steer };

    // Speed-governed throttle & corner braking (pure integer mm/s targets).
    let throttle = 760;
    let brake = 0;
    let handbrake = 0;

    if dot < 0 {
        if speed > 14000 {
            throttle = 0;
            brake = 600;
        } else {
            throttle = 520;
            brake = 0;
        }
    } else if abs_steer > 650 {
        if speed > 18000 {
            throttle = 150;
            brake = 400;
        } else {
            throttle = 560;
        }
    } else if speed > 36000 {
        throttle = 350;
    } else {
        throttle = 820;
    }

    // Biome-adaptive drivetrain selection for traction across Rock, Sand, Mud, Snow/Ice.
    let desired_dt = sxs_drivetrain_4wd();
    if biome == sxs_biome_red_rock() || biome == sxs_biome_alpine_mud() {
        desired_dt = sxs_drivetrain_diff_lock();
    } else if biome == sxs_biome_desert_dunes() && abs_steer < 400 {
        desired_dt = sxs_drivetrain_4wd();
    }

    if q.get_int("drivetrain") != desired_dt {
        cmds.emit("sxs.set_drivetrain", #{
            drivetrain: desired_dt
        });
    }

    cmds.emit("sxs.bot_drive", #{
        throttle: throttle,
        brake: brake,
        steer: steer,
        handbrake: handbrake
    });

    cmds.emit("sxs.hud_user", #{
        slot: 13,
        value: steer
    });
}

fn on_checkpoint(q, cp, cmds) {
    cmds.emit("sxs.bonus_score", #{
        delta: 200
    });
}
