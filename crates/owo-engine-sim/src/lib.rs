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
mod world;

pub use camera::{VisualCamera, VisualCameraMode};
pub use collision::{
    Aabb, Capsule, ContactFeature, Sphere, SurfaceTag, SweepHit, Triangle, sweep_sphere_triangle,
};
pub use driver::{SimDriver, SimError, TickReceipt};
pub use header::{RngState, SimHeader};
pub use pool::{Pool, PoolError, PoolHandle, PoolPod};
pub use snapshot::{Snapshot, SnapshotRing};
pub use world::World;
