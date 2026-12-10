// SxS / UTV Layer 3 Rhai (no_float) tuning preset: Rock Crawler
// High articulation, soft plush springs, minimal anti-roll, DiffLock drivetrain,
// high low-end crawl torque, and tight low-speed steering.

fn on_init(q, cmds) {
    cmds.emit("sxs.set_tuning", #{
        preset_id: sxs_preset_rock_crawler(),
        drivetrain: sxs_drivetrain_diff_lock(),
        rest_length: sxs_fixed_milli(680),
        max_compression: sxs_fixed_milli(620),
        bump_stop_start: sxs_fixed_milli(520),
        spring_stiffness: sxs_fixed_milli(8),
        damper_rate: sxs_fixed_milli(72),
        bump_stop_stiffness: sxs_fixed_milli(95),
        max_suspension_force: sxs_fixed_milli(65),
        front_anti_roll: sxs_fixed_milli(1),
        rear_anti_roll: sxs_fixed_milli(1),
        max_anti_roll_force: sxs_fixed_milli(6),
        max_drive_torque: sxs_fixed_milli(9),
        max_brake_torque: sxs_fixed_milli(12),
        max_wheel_omega: sxs_fixed_milli(2500),
        max_steer_angle_deg: 36,
        steer_rate_deg: 4
    });
    cmds.emit("sxs.hud_user", #{
        slot: 12,
        value: 101
    });
}

fn on_tick(q, cmds) {
    let mode = q.get_int("mode");
    let grounded = q.get_int("grounded_wheels");
    cmds.emit("sxs.hud_user", #{
        slot: 12,
        value: 101
    });
    if mode == sxs_mode_rock_crawl() && grounded >= 3 && q.tick() > 0 && (q.tick() % 60) == 0 {
        cmds.emit("sxs.bonus_score", #{
            delta: 25
        });
    }
}

fn on_checkpoint(q, cp, cmds) {
    cmds.emit("sxs.bonus_score", #{
        delta: 100
    });
}
