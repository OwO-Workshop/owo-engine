//! Deterministic passive-library simulation core for OwO Engine.
#![forbid(
    clippy::disallowed_types,
    clippy::disallowed_methods,
    clippy::float_arithmetic,
    clippy::float_cmp,
    clippy::float_cmp_const
)]
#![deny(clippy::cast_possible_truncation)]

mod bisect;
mod broadphase;
mod camera;
mod chassis;
mod collision;
mod driver;
mod header;
mod kcc;
mod parity;
mod pool;
mod snapshot;
mod substep;
mod sxs;
mod tape;
mod world;

pub use bisect::{
    BisectError, BisectOutcome, BisectReport, BisectSearch, DivergenceDetail, FieldDiff, WorldDiff,
    bisect_earliest_divergence, ceil_log2, diff_sim_header, replay_bisect,
};
pub use broadphase::{
    BroadphaseError, BvhNode, ColliderId, DEFAULT_BUCKET_COUNT, DEFAULT_CELL_SHIFT, DualBroadphase,
    DynamicEntry, MAX_LOCAL_COORD, MAX_LOCAL_COORD_BITS, OverlapHit, QueryHit, SpatialHash,
    StaticBvh, is_valid_local_coord, is_valid_local_coord_bits, ray_intersects_aabb,
    ray_vs_aabb_hit, sweep_sphere_aabb,
};
pub use camera::{VisualCamera, VisualCameraMode};
pub use chassis::{
    ChassisConfig, ChassisHull, ChassisState, ChassisStepReport, ChassisWrench, HullSphere,
    MAX_DEPENETRATION_ITERS, MAX_HULL_SPHERES, apply_world_inv_inertia, compute_gyroscopic_delta,
    integrate_orientation, step_chassis, step_chassis_with_origin,
};
pub use collision::{
    Aabb, Capsule, ContactFeature, Sphere, SurfaceTag, SweepHit, Triangle, sweep_sphere_triangle,
};
pub use driver::{SimDriver, SimError, TickReceipt};
pub use header::{RngState, SimHeader};
pub use kcc::{
    DEFAULT_MAX_SLOPE_COS, DEFAULT_MIN_GRIP_TRACTION, InputSnapshot, KccConfig, KccState,
    KccStepReport, MAX_SLIDE_ITERATIONS, SlideOutcome, is_walkable_normal, move_and_slide,
    step_kcc, surface_traction,
};
pub use parity::{
    CORE_PARITY_DEFAULT_TICKS, CORE_PARITY_MAP_HASH, CORE_PARITY_SEED, CORE_PARITY_TICK_RATE_HZ,
    CoreParityInput, CoreParityWorld, record_core_parity_tape, verify_core_parity_tape,
};
pub use pool::{Pool, PoolError, PoolHandle, PoolPod};
pub use snapshot::{Snapshot, SnapshotRing};
pub use substep::{
    FIXED_DT, FIXED_DT_60HZ, FIXED_DT_120HZ, FIXED_DT_HZ, LOCKED_SUBSTEP_RATE,
    MAX_SUBSTEPS_PER_FRAME, PHYS06_SOAK_DEFAULT_TICKS, PHYS06_SOAK_MAP_HASH, PHYS06_SOAK_SEED,
    Phys06SoakReport, Phys06SoakStepCtx, Phys06SoakWorld, SubstepRate, SubstepStabilityMetrics,
    TimestepConfig, TimestepError, audit_sxs_state, build_phys06_mixed_terrain_bvh,
    run_phys06_soak, run_substep_stability_bench, step_sxs_frame, sxs_config_for_rate,
};
pub use sxs::{
    DrivetrainMode, SxsConfig, SxsInput, SxsState, SxsStepReport, SxsVisualReadout,
    TireSurfaceProfile, WHEEL_COUNT, WHEEL_FL, WHEEL_FR, WHEEL_RL, WHEEL_RR, WheelArticulation,
    WheelConfig, WheelState, compute_anti_roll_forces, compute_drivetrain_torque_split,
    compute_suspension_force, pacejka_lite_curve, pacejka_lite_grip, step_sxs,
    step_sxs_with_origin, tire_surface_profile,
};
pub use tape::{
    DEFAULT_MAX_ENCODED_BYTES, ReferenceInput, ReferenceWorld, ReplayVerifyError,
    ReplayVerifyReport, TAPE_FORMAT_VERSION, TAPE_HEADER_BYTES, TAPE_MAGIC, Tape, TapeBuilder,
    TapeError, TapeFrameIter, TapeHeader, TapeLimits, TapeRunIter, decode_base64url,
    decode_tape_fragment, decode_tape_fragment_with_limits, encode_base64url, encode_tape_fragment,
    hex_decode_32, hex_encode_32, record_reference_tape, verify_reference_tape, verify_replay,
};
pub use world::World;
