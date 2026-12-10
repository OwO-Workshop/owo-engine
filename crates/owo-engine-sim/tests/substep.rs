//! 4-tier verification tests for `PHYS-06` sub-step rate validation (`60 Hz` vs. `120 Hz`)
//! and `FIXED_DT` contract.

use owo_engine_math::Fixed;
use owo_engine_sim::{
    FIXED_DT, FIXED_DT_60HZ, FIXED_DT_120HZ, FIXED_DT_HZ, LOCKED_SUBSTEP_RATE,
    MAX_SUBSTEPS_PER_FRAME, PHYS06_SOAK_SEED, SubstepRate, SxsConfig, TimestepConfig,
    TimestepError, run_phys06_soak, run_substep_stability_bench, sxs_config_for_rate,
};

// ---------------------------------------------------------------------------
// Tier 1: Unit (< 1 s) — Sub-step timing & FIXED_DT config validation
// ---------------------------------------------------------------------------

#[test]
fn tier1_substep_rate_constants_and_parsing() {
    assert_eq!(SubstepRate::from_hz(60), Ok(SubstepRate::Hz60));
    assert_eq!(SubstepRate::from_hz(120), Ok(SubstepRate::Hz120));
    assert_eq!(
        SubstepRate::from_hz(0),
        Err(TimestepError::UnsupportedRateHz(0))
    );
    assert_eq!(
        SubstepRate::from_hz(30),
        Err(TimestepError::UnsupportedRateHz(30))
    );
    assert_eq!(
        SubstepRate::from_hz(90),
        Err(TimestepError::UnsupportedRateHz(90))
    );
    assert_eq!(
        SubstepRate::from_hz(240),
        Err(TimestepError::UnsupportedRateHz(240))
    );

    assert_eq!(SubstepRate::Hz60.hz(), 60);
    assert_eq!(SubstepRate::Hz120.hz(), 120);
    assert_eq!(SubstepRate::Hz60.substeps_per_60hz_frame(), 1);
    assert_eq!(SubstepRate::Hz120.substeps_per_60hz_frame(), 2);
    assert_eq!(SubstepRate::Hz60.dt_fixed(), FIXED_DT_60HZ);
    assert_eq!(SubstepRate::Hz120.dt_fixed(), FIXED_DT_120HZ);
    // Exact 2:1 integer bit ratio between 60 Hz and 120 Hz Q16.16 dt.
    assert_eq!(FIXED_DT_60HZ.to_bits(), FIXED_DT_120HZ.to_bits() * 2);

    assert_eq!(FIXED_DT_HZ, LOCKED_SUBSTEP_RATE.hz());
    assert_eq!(FIXED_DT, LOCKED_SUBSTEP_RATE.dt_fixed());
}

#[test]
fn tier1_timestep_config_validation_fails_closed() {
    let cfg60 = TimestepConfig::for_rate(SubstepRate::Hz60);
    assert_eq!(cfg60.rate(), SubstepRate::Hz60);
    assert_eq!(cfg60.dt_fixed(), FIXED_DT_60HZ);
    assert_eq!(cfg60.dt_micros(), 16_667);

    let cfg120 = TimestepConfig::for_rate(SubstepRate::Hz120);
    assert_eq!(cfg120.rate(), SubstepRate::Hz120);
    assert_eq!(cfg120.dt_fixed(), FIXED_DT_120HZ);
    assert_eq!(cfg120.dt_micros(), 8_333);

    // Reject max_substeps_per_frame < substeps_per_60hz_frame.
    assert_eq!(
        TimestepConfig::try_new(SubstepRate::Hz60, 0, 50_000),
        Err(TimestepError::MaxSubstepsTooSmall {
            rate_hz: 60,
            min_required: 1,
            actual: 0,
        })
    );
    assert_eq!(
        TimestepConfig::try_new(SubstepRate::Hz120, 1, 50_000),
        Err(TimestepError::MaxSubstepsTooSmall {
            rate_hz: 120,
            min_required: 2,
            actual: 1,
        })
    );

    // Reject max_substeps_per_frame > MAX_SUBSTEPS_PER_FRAME.
    assert_eq!(
        TimestepConfig::try_new(SubstepRate::Hz60, MAX_SUBSTEPS_PER_FRAME + 1, 50_000),
        Err(TimestepError::MaxSubstepsExceedsLimit {
            max_allowed: MAX_SUBSTEPS_PER_FRAME,
            actual: MAX_SUBSTEPS_PER_FRAME + 1,
        })
    );

    // Reject accumulator_clamp_us < one sub-step duration.
    assert_eq!(
        TimestepConfig::try_new(SubstepRate::Hz60, 4, 16_666),
        Err(TimestepError::AccumulatorClampTooSmall {
            min_micros: 16_667,
            actual_micros: 16_666,
        })
    );
    assert_eq!(
        TimestepConfig::try_new(SubstepRate::Hz120, 4, 8_332),
        Err(TimestepError::AccumulatorClampTooSmall {
            min_micros: 8_333,
            actual_micros: 8_332,
        })
    );
}

#[test]
fn tier1_integer_accumulator_spiral_of_death_clamp() {
    let cfg60 = TimestepConfig::for_rate(SubstepRate::Hz60);
    let (steps, rem) = cfg60.accumulate_substeps(0, 16_667);
    assert_eq!(steps, 1);
    assert_eq!(rem, 0);

    // Huge host stall (1 second) clamps to accumulator_clamp_us and caps at max_substeps_per_frame.
    let (stall_steps, stall_rem) = cfg60.accumulate_substeps(0, 1_000_000);
    assert_eq!(stall_steps, cfg60.max_substeps_per_frame());
    assert!(stall_rem < cfg60.accumulator_clamp_us());

    let cfg120 = TimestepConfig::for_rate(SubstepRate::Hz120);
    let (steps120, rem120) = cfg120.accumulate_substeps(0, 16_667);
    assert_eq!(steps120, 2);
    assert_eq!(rem120, 1);
}

#[test]
fn tier1_sxs_config_for_rate_preserves_60hz_and_scales_120hz_without_underflow() {
    let cfg60 = sxs_config_for_rate(SubstepRate::Hz60);
    assert_eq!(cfg60, SxsConfig::default());

    let cfg120 = sxs_config_for_rate(SubstepRate::Hz120);
    assert!(cfg120.chassis.gravity > Fixed::ZERO);
    assert!(cfg120.spring_stiffness > Fixed::ZERO);
    assert!(cfg120.damper_rate > Fixed::ZERO);
    assert!(cfg120.bump_stop_stiffness > Fixed::ZERO);
    assert!(cfg120.max_suspension_force > Fixed::ZERO);
    assert!(cfg120.front_anti_roll > Fixed::ZERO);
    assert!(cfg120.rear_anti_roll > Fixed::ZERO);
    assert!(cfg120.max_drive_torque > Fixed::ZERO);
    assert!(cfg120.max_brake_torque > Fixed::ZERO);
    assert!(cfg120.chassis.gravity < cfg60.chassis.gravity);
    assert!(cfg120.spring_stiffness < cfg60.spring_stiffness);
    assert!(cfg120.damper_rate < cfg60.damper_rate);
    assert_eq!(cfg120.wheel_radius, cfg60.wheel_radius);
    assert_eq!(cfg120.rest_length, cfg60.rest_length);
    assert_eq!(cfg120.max_compression, cfg60.max_compression);
}

// ---------------------------------------------------------------------------
// Tier 2: Integration (1-5 s) — 60 Hz vs 120 Hz suspension stability benchmark
// ---------------------------------------------------------------------------

#[test]
fn tier2_substep_stability_bench_60hz_and_120hz_hold_invariants() {
    let m60 = run_substep_stability_bench(SubstepRate::Hz60);
    let m120 = run_substep_stability_bench(SubstepRate::Hz120);

    assert_eq!(m60.rate_hz, 60);
    assert_eq!(m120.rate_hz, 120);
    assert_eq!(
        m60.invariant_violations, 0,
        "60 Hz stability bench violated invariants"
    );
    assert_eq!(
        m60.saturation_faults, 0,
        "60 Hz stability bench hit saturation"
    );
    assert_eq!(
        m120.invariant_violations, 0,
        "120 Hz stability bench violated invariants"
    );
    assert_eq!(
        m120.saturation_faults, 0,
        "120 Hz stability bench hit saturation"
    );

    // Both profiles must make positive rock-crawl progress and achieve jump airtime.
    assert!(m60.crawl_z_progress_bits > 0);
    assert!(m120.crawl_z_progress_bits > 0);
    assert!(m60.jump_airborne_frames > 0);
    assert!(m120.jump_airborne_frames > 0);

    // Deterministic repeat check.
    assert_eq!(m60, run_substep_stability_bench(SubstepRate::Hz60));
    assert_eq!(m120, run_substep_stability_bench(SubstepRate::Hz120));
}

#[test]
fn tier2_phys06_soak_short_smoke_zero_faults_and_deterministic() {
    let r1 = run_phys06_soak(LOCKED_SUBSTEP_RATE, 2_000, PHYS06_SOAK_SEED).expect("soak run 1");
    let r2 = run_phys06_soak(LOCKED_SUBSTEP_RATE, 2_000, PHYS06_SOAK_SEED).expect("soak run 2");

    assert_eq!(r1, r2, "PHYS-06 soak must be bit-exact deterministic");
    assert_eq!(r1.ticks_executed, 2_000);
    assert_eq!(r1.saturation_faults, 0);
    assert_eq!(r1.invariant_violations, 0);
    assert!(r1.drivetrain_switches > 0);
    assert!(r1.grounded_wheel_ticks > 0);
}
