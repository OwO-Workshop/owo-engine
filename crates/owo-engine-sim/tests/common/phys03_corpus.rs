// Shared 100k-tick KCC obstacle course corpus compiled into both native tests
// and the `wasm32-unknown-unknown` parity probe.

const OBSTACLE_COURSE_TICKS: u64 = 100_000;

fn push_quad(
    tris: &mut Vec<Triangle>,
    a: FxVec3,
    b: FxVec3,
    c: FxVec3,
    d: FxVec3,
    surface: SurfaceTag,
) {
    tris.push(Triangle::new(a, b, c, surface));
    tris.push(Triangle::new(a, c, d, surface));
}

fn push_box(tris: &mut Vec<Triangle>, min: FxVec3, max: FxVec3, surface: SurfaceTag) {
    let v000 = FxVec3::new(min.x, min.y, min.z);
    let v100 = FxVec3::new(max.x, min.y, min.z);
    let v010 = FxVec3::new(min.x, max.y, min.z);
    let v110 = FxVec3::new(max.x, max.y, min.z);
    let v001 = FxVec3::new(min.x, min.y, max.z);
    let v101 = FxVec3::new(max.x, min.y, max.z);
    let v011 = FxVec3::new(min.x, max.y, max.z);
    let v111 = FxVec3::new(max.x, max.y, max.z);

    // Top (+Y)
    push_quad(tris, v010, v011, v111, v110, surface);
    // Front (-Z)
    push_quad(tris, v000, v010, v110, v100, surface);
    // Back (+Z)
    push_quad(tris, v101, v111, v011, v001, surface);
    // Left (-X)
    push_quad(tris, v001, v011, v010, v000, surface);
    // Right (+X)
    push_quad(tris, v100, v110, v111, v101, surface);
}

fn build_obstacle_course_bvh() -> StaticBvh {
    let mut tris = Vec::new();
    let f = |n: i16| Fixed::from_int(n);
    let half = Fixed::HALF;
    let quarter = Fixed::from_bits(Fixed::SCALE / 4);

    // 1. Main arena floor split into .ground, .ice, and .mud zones (y = 0).
    // .ground: x in [-12, 4], z in [-12, 12]
    push_quad(
        &mut tris,
        FxVec3::new(f(-12), f(0), f(-12)),
        FxVec3::new(f(-12), f(0), f(12)),
        FxVec3::new(f(4), f(0), f(12)),
        FxVec3::new(f(4), f(0), f(-12)),
        SurfaceTag::Ground,
    );
    // .ice strip: x in [4, 12], z in [-12, 0]
    push_quad(
        &mut tris,
        FxVec3::new(f(4), f(0), f(-12)),
        FxVec3::new(f(4), f(0), f(0)),
        FxVec3::new(f(12), f(0), f(0)),
        FxVec3::new(f(12), f(0), f(-12)),
        SurfaceTag::Ice,
    );
    // .mud strip: x in [4, 12], z in [0, 12]
    push_quad(
        &mut tris,
        FxVec3::new(f(4), f(0), f(0)),
        FxVec3::new(f(4), f(0), f(12)),
        FxVec3::new(f(12), f(0), f(12)),
        FxVec3::new(f(12), f(0), f(0)),
        SurfaceTag::Mud,
    );

    // 2. Walkable .rock ramp (slope ~26.5 deg: rises 2 units over 4 units).
    push_quad(
        &mut tris,
        FxVec3::new(f(-8), f(0), f(-4)),
        FxVec3::new(f(-8), f(0), f(0)),
        FxVec3::new(f(-4), f(2), f(0)),
        FxVec3::new(f(-4), f(2), f(-4)),
        SurfaceTag::Rock,
    );

    // 3. Two-step staircase (.ground, 0.25 unit risers <= 0.5 step_height).
    push_box(
        &mut tris,
        FxVec3::new(f(-2), f(0), f(2)),
        FxVec3::new(f(2), quarter, f(4)),
        SurfaceTag::Ground,
    );
    push_box(
        &mut tris,
        FxVec3::new(f(-2), f(0), f(4)),
        FxVec3::new(f(2), half, f(6)),
        SurfaceTag::Ground,
    );

    // 4. Acute crease wedge (~30 deg) on the -Z side of the arena.
    push_quad(
        &mut tris,
        FxVec3::new(f(-3), f(0), f(-6)),
        FxVec3::new(f(-3), f(4), f(-6)),
        FxVec3::new(f(0), f(4), f(-10)),
        FxVec3::new(f(0), f(0), f(-10)),
        SurfaceTag::Rock,
    );
    push_quad(
        &mut tris,
        FxVec3::new(f(0), f(0), f(-10)),
        FxVec3::new(f(0), f(4), f(-10)),
        FxVec3::new(f(3), f(4), f(-6)),
        FxVec3::new(f(3), f(0), f(-6)),
        SurfaceTag::Rock,
    );

    // 5. Enclosing perimeter walls at +/-12 (height 8) so character never leaves arena.
    push_quad(
        &mut tris,
        FxVec3::new(f(-12), f(0), f(-12)),
        FxVec3::new(f(-12), f(8), f(-12)),
        FxVec3::new(f(12), f(8), f(-12)),
        FxVec3::new(f(12), f(0), f(-12)),
        SurfaceTag::Rock,
    );
    push_quad(
        &mut tris,
        FxVec3::new(f(12), f(0), f(12)),
        FxVec3::new(f(12), f(8), f(12)),
        FxVec3::new(f(-12), f(8), f(12)),
        FxVec3::new(f(-12), f(0), f(12)),
        SurfaceTag::Rock,
    );
    push_quad(
        &mut tris,
        FxVec3::new(f(-12), f(0), f(12)),
        FxVec3::new(f(-12), f(8), f(12)),
        FxVec3::new(f(-12), f(8), f(-12)),
        FxVec3::new(f(-12), f(0), f(-12)),
        SurfaceTag::Rock,
    );
    push_quad(
        &mut tris,
        FxVec3::new(f(12), f(0), f(-12)),
        FxVec3::new(f(12), f(8), f(-12)),
        FxVec3::new(f(12), f(8), f(12)),
        FxVec3::new(f(12), f(0), f(12)),
        SurfaceTag::Rock,
    );

    StaticBvh::build(&tris).expect("valid obstacle course StaticBvh")
}

fn fnv1a_mix_state(mut h: u64, state: &KccState) -> u64 {
    let words = [
        state.pos_x.cast_unsigned(),
        state.pos_y.cast_unsigned(),
        state.pos_z.cast_unsigned(),
        state.vel_x.cast_unsigned(),
        state.vel_y.cast_unsigned(),
        state.vel_z.cast_unsigned(),
        state.contact_normal_x.cast_unsigned(),
        state.contact_normal_y.cast_unsigned(),
        state.contact_normal_z.cast_unsigned(),
        state.contact_traction.cast_unsigned(),
        state.flags,
        u32::from(state.contact_surface) | (u32::from(state.last_slide_iters) << 8),
    ];
    for w in words {
        for b in w.to_le_bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01B3);
        }
    }
    h
}

/// Deterministic 100k-tick obstacle course replay.
///
/// Returns `0` on any invariant violation (tunneling, overflow drift, or slide iteration bound
/// exceeded); otherwise returns a non-zero 64-bit FNV-1a digest over periodic checkpoints and
/// final KCC state.
fn run_phys03_100k_obstacle_course() -> u64 {
    let bvh = build_obstacle_course_bvh();
    let bp = DualBroadphase::static_only(&bvh);
    let config = KccConfig::default();

    let mut state = KccState::at(FxVec3::new(
        Fixed::ZERO,
        Fixed::from_int(1),
        Fixed::ZERO,
    ));

    let mut digest = 0xcbf2_9ce4_8422_2325u64;
    let bound_xz = Fixed::from_int(13).to_bits();
    let min_y = Fixed::from_bits(-Fixed::SCALE / 4).to_bits(); // -0.25 (zero floor tunneling)
    let max_y = Fixed::from_int(20).to_bits();

    for tick in 0..OBSTACLE_COURSE_TICKS {
        // Deterministic multi-phase input script that visits stairs, ramp, ice, mud, corners, and crease.
        let phase = (tick / 120) % 8;
        let (mx, mz) = match phase {
            0 => (32_767i16, 16_384i16),
            1 => (32_767, -24_576),
            2 => (-32_767, -32_767),
            3 => (-16_384, 32_767),
            4 => (0, 32_767),
            5 => (24_576, 24_576),
            6 => (-32_767, 0),
            _ => (16_384, -32_767),
        };
        let mut buttons = 0u32;
        if tick.is_multiple_of(97) {
            buttons |= InputSnapshot::BUTTON_JUMP;
        }
        if (tick / 240) % 2 == 1 {
            buttons |= InputSnapshot::BUTTON_SPRINT;
        }
        let input = InputSnapshot::new(buttons, mx, mz);
        let report = step_kcc(&mut state, &config, &input, &bp);

        // Bounded slide iterations invariant.
        if report.horizontal_slide_iters > config.max_slide_iterations
            || report.vertical_slide_iters > config.max_slide_iterations
        {
            return 0;
        }

        // Zero tunneling & zero fixed-point overflow drift invariant.
        if state.pos_x.abs() > bound_xz
            || state.pos_z.abs() > bound_xz
            || state.pos_y < min_y
            || state.pos_y > max_y
        {
            return 0;
        }
        if state.vel_x == i32::MIN
            || state.vel_x == i32::MAX
            || state.vel_y == i32::MIN
            || state.vel_y == i32::MAX
            || state.vel_z == i32::MIN
            || state.vel_z == i32::MAX
        {
            return 0;
        }

        if tick % 1_000 == 999 {
            digest = fnv1a_mix_state(digest, &state);
        }
    }

    digest = fnv1a_mix_state(digest, &state);
    if digest == 0 { 1 } else { digest }
}
