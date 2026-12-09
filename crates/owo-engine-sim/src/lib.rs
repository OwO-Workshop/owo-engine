//! Deterministic passive-library simulation core for OwO Engine.
#![forbid(
    clippy::disallowed_types,
    clippy::disallowed_methods,
    clippy::float_arithmetic,
    clippy::float_cmp,
    clippy::float_cmp_const
)]
#![deny(clippy::cast_possible_truncation)]

mod camera;
mod collision;
mod driver;
mod header;
mod pool;
mod snapshot;
mod tape;
mod world;

pub use camera::{VisualCamera, VisualCameraMode};
pub use collision::{
    Aabb, Capsule, ContactFeature, Sphere, SurfaceTag, SweepHit, Triangle, sweep_sphere_triangle,
};
pub use driver::{SimDriver, SimError, TickReceipt};
pub use header::{RngState, SimHeader};
pub use pool::{Pool, PoolError, PoolHandle, PoolPod};
pub use snapshot::{Snapshot, SnapshotRing};
pub use tape::{
    DEFAULT_MAX_ENCODED_BYTES, DEFAULT_MAX_INPUT_BYTES, DEFAULT_MAX_RUNS, DEFAULT_MAX_TICKS,
    ReferenceInput, ReferenceWorld, ReplayVerifyError, ReplayVerifyReport, TAPE_FORMAT_VERSION,
    TAPE_HEADER_BYTES, TAPE_MAGIC, Tape, TapeBuilder, TapeError, TapeFrameIter, TapeHeader,
    TapeLimits, TapeRunIter, decode_base64url, decode_base64url_bounded, decode_tape_fragment,
    decode_tape_fragment_with_limits, encode_base64url, encode_tape_fragment, hex_decode_32,
    hex_encode_32, record_reference_tape, verify_reference_tape, verify_replay,
};
pub use world::World;
