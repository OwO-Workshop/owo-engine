//! Minimal deterministic `SxsWorld` simulation stub for `GAME-01` baseline parity.

use bytemuck::{Pod, Zeroable};
use owo_engine_math::Angle;
use owo_engine_sim::{SimHeader, World};

/// Canonical deterministic driving input applied on each simulation tick.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SxsInput {
    pub throttle: i16,
    pub brake: i16,
    pub steer: i16,
    pub handbrake: u8,
    pub input_ref_yaw: Angle,
}

/// Passive-library `#[repr(C)]` POD world stub with [`SimHeader`] at byte offset `0`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
pub struct SxsWorld {
    pub header: SimHeader,
    pub input_ref_yaw_bam: u32,
    pub last_steer: i32,
    pub last_throttle: i32,
    pub last_brake: i32,
    pub handbrake_ticks: u64,
}

impl SxsWorld {
    /// Construct a fresh `SxsWorld` stub seeded with `world_seed` and `map_hash`.
    #[inline]
    pub fn new(world_seed: u64, map_hash: [u8; 32]) -> Self {
        Self {
            header: SimHeader::new(world_seed, map_hash),
            input_ref_yaw_bam: 0,
            last_steer: 0,
            last_throttle: 0,
            last_brake: 0,
            handbrake_ticks: 0,
        }
    }
}

impl World for SxsWorld {
    type Input = SxsInput;

    #[inline]
    fn header(&self) -> &SimHeader {
        &self.header
    }

    #[inline]
    fn header_mut(&mut self) -> &mut SimHeader {
        &mut self.header
    }

    fn step(&mut self, input: &Self::Input) {
        self.header.tick_count = self.header.tick_count.wrapping_add(1);
        self.input_ref_yaw_bam = input.input_ref_yaw.to_bits();
        self.last_steer = i32::from(input.steer);
        self.last_throttle = i32::from(input.throttle);
        self.last_brake = i32::from(input.brake);
        if input.handbrake != 0 {
            self.handbrake_ticks = self.handbrake_ticks.saturating_add(1);
        }
    }
}
