// SxS / UTV Layer 3 Rhai (no_float) tuning preset: Dune Runner
// Firm high-speed desert springs, stiff anti-roll stability, 2WD rear-drive,
// progressive landing bump stops, and high top wheel speed.

fn on_init(q, cmds) {
    cmds.emit("sxs.set_tuning", #{
        preset_id: sxs_preset_dune_runner(),
        drivetrain: sxs_drivetrain_2wd(),
        rest_length: sxs_fixed_milli(640),
        max_compression: sxs_fixed_milli(580),
        bump_stop_start: sxs_fixed_milli(460),
        spring_stiffness: sxs_fixed_milli(14),
        damper_rate: sxs_fixed_milli(54),
        bump_stop_stiffness: sxs_fixed_milli(110),
        max_suspension_force: sxs_fixed_milli(78),
        front_anti_roll: sxs_fixed_milli(7),
        rear_anti_roll: sxs_fixed_milli(6),
        max_anti_roll_force: sxs_fixed_milli(20),
        max_drive_torque: sxs_fixed_milli(8),
        max_brake_torque: sxs_fixed_milli(9),
        max_wheel_omega: sxs_fixed_milli(5500),
        max_steer_angle_deg: 26,
        steer_rate_deg: 3
    });
    cmds.emit("sxs.hud_user", #{
        slot: 12,
        value: 202
    });
}

fn on_tick(q, cmds) {
    let mode = q.get_int("mode");
    let air_ticks = q.get_int("air_ticks");
    cmds.emit("sxs.hud_user", #{
        slot: 12,
        value: 202
    });
    if mode == sxs_mode_jump() && air_ticks > 0 && (air_ticks % 15) == 0 {
        cmds.emit("sxs.bonus_score", #{
            delta: 50
        });
    }
}

fn on_checkpoint(q, cp, cmds) {
    cmds.emit("sxs.bonus_score", #{
        delta: 150
    });
}
