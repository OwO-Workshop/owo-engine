//! Host/render-side visual camera state kept strictly outside [`crate::World`].
//!
//! Only the mechanical [`VisualCamera::input_ref_yaw`] (`Angle` BAM) may cross into
//! `World::Input`. Orbit, pitch, zoom, camera mode, and follow offsets never enter
//! `World`, `state_hash`, or `chain_hash`.

use owo_engine_math::{Angle, Fixed, FxVec3};

/// Visual camera presentation mode (strictly outside simulation state).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum VisualCameraMode {
    #[default]
    Follow,
    Orbit,
    FreeFly,
}

/// Visual-only camera state owned outside [`crate::World`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VisualCamera {
    pub mode: VisualCameraMode,
    pub orbit_yaw: Angle,
    pub orbit_pitch: Angle,
    pub follow_offset: FxVec3,
    /// Mechanical camera-relative steering reference yaw (`Angle` BAM) — the only camera value
    /// permitted to enter [`crate::World`] via `World::Input`.
    pub input_ref_yaw: Angle,
    zoom_distance: Fixed,
}

impl VisualCamera {
    /// Construct a visual camera with the given mechanical `input_ref_yaw` and non-negative zoom.
    #[inline]
    pub const fn new(input_ref_yaw: Angle, zoom_distance: Fixed) -> Self {
        let clamped_zoom = if zoom_distance.to_bits() < 0 {
            Fixed::ZERO
        } else {
            zoom_distance
        };
        Self {
            mode: VisualCameraMode::Follow,
            orbit_yaw: input_ref_yaw,
            orbit_pitch: Angle::ZERO,
            follow_offset: FxVec3::ZERO,
            input_ref_yaw,
            zoom_distance: clamped_zoom,
        }
    }

    #[inline]
    pub const fn zoom_distance(&self) -> Fixed {
        self.zoom_distance
    }

    /// Mutate visual orbit yaw/pitch without altering [`Self::input_ref_yaw`].
    #[inline]
    pub fn orbit(&mut self, delta_yaw: Angle, delta_pitch: Angle) {
        self.orbit_yaw = self.orbit_yaw.wrapping_add(delta_yaw);
        self.orbit_pitch = self.orbit_pitch.wrapping_add(delta_pitch);
    }

    /// Mutate visual zoom distance (saturating, clamped to `>= 0`).
    #[inline]
    pub fn zoom(&mut self, delta_distance: Fixed) {
        let next = self.zoom_distance.saturating_add(delta_distance);
        self.zoom_distance = if next.to_bits() < 0 {
            Fixed::ZERO
        } else {
            next
        };
    }

    /// Explicitly latch the current visual `orbit_yaw` as the mechanical `input_ref_yaw`.
    #[inline]
    pub fn latch_orbit_as_input_ref_yaw(&mut self) {
        self.input_ref_yaw = self.orbit_yaw;
    }
}

impl Default for VisualCamera {
    #[inline]
    fn default() -> Self {
        Self::new(Angle::ZERO, Fixed::from_int(8))
    }
}
