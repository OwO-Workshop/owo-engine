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
    mode: VisualCameraMode,
    orbit_yaw: Angle,
    orbit_pitch: Angle,
    zoom_distance: Fixed,
    follow_offset: FxVec3,
    input_ref_yaw: Angle,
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
            zoom_distance: clamped_zoom,
            follow_offset: FxVec3::ZERO,
            input_ref_yaw,
        }
    }

    #[inline]
    pub const fn mode(&self) -> VisualCameraMode {
        self.mode
    }

    #[inline]
    pub const fn orbit_yaw(&self) -> Angle {
        self.orbit_yaw
    }

    #[inline]
    pub const fn orbit_pitch(&self) -> Angle {
        self.orbit_pitch
    }

    #[inline]
    pub const fn zoom_distance(&self) -> Fixed {
        self.zoom_distance
    }

    #[inline]
    pub const fn follow_offset(&self) -> FxVec3 {
        self.follow_offset
    }

    /// Mechanical camera-relative steering reference yaw (`Angle` BAM).
    ///
    /// This is the only camera value permitted to enter [`crate::World`] via `World::Input`.
    #[inline]
    pub const fn input_ref_yaw(&self) -> Angle {
        self.input_ref_yaw
    }

    #[inline]
    pub fn set_mode(&mut self, mode: VisualCameraMode) {
        self.mode = mode;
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

    #[inline]
    pub fn set_follow_offset(&mut self, offset: FxVec3) {
        self.follow_offset = offset;
    }

    /// Explicitly update the mechanical steering reference yaw (`Angle` BAM).
    #[inline]
    pub fn set_input_ref_yaw(&mut self, yaw: Angle) {
        self.input_ref_yaw = yaw;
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
