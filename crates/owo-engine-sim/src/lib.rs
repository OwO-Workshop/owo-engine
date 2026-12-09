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
mod camera;
mod collision;
mod driver;
mod header;
mod parity;
mod pool;
mod snapshot;
mod tape;
mod world;

pub use bisect::{
    BisectError, BisectOutcome, BisectReport, BisectSearch, DivergenceDetail, FieldDiff, WorldDiff,
    bisect_earliest_divergence, ceil_log2, diff_sim_header, replay_bisect,
};
pub use camera::{VisualCamera, VisualCameraMode};
pub use collision::{
    Aabb, Capsule, ContactFeature, Sphere, SurfaceTag, SweepHit, Triangle, sweep_sphere_triangle,
};
pub use driver::{SimDriver, SimError, TickReceipt};
pub use header::{RngState, SimHeader};
pub use parity::{
    CORE_PARITY_DEFAULT_TICKS, CORE_PARITY_MAP_HASH, CORE_PARITY_SEED, CORE_PARITY_TICK_RATE_HZ,
    CoreParityInput, CoreParityWorld, record_core_parity_tape, verify_core_parity_tape,
};
pub use pool::{Pool, PoolError, PoolHandle, PoolPod};
pub use snapshot::{Snapshot, SnapshotRing};
pub use tape::{
    DEFAULT_MAX_ENCODED_BYTES, ReferenceInput, ReferenceWorld, ReplayVerifyError,
    ReplayVerifyReport, TAPE_FORMAT_VERSION, TAPE_HEADER_BYTES, TAPE_MAGIC, Tape, TapeBuilder,
    TapeError, TapeFrameIter, TapeHeader, TapeLimits, TapeRunIter, decode_base64url,
    decode_tape_fragment, decode_tape_fragment_with_limits, encode_base64url, encode_tape_fragment,
    hex_decode_32, hex_encode_32, record_reference_tape, verify_reference_tape, verify_replay,
};
pub use world::World;
