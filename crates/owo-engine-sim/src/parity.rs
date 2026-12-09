//! Deterministic Core Parity Fixture (`CoreParityWorld`) shared between native CI targets
//! (`aarch64-macos`, `x86_64-linux`) and the shipped `wasm32-unknown-unknown` `.wasm` artifact.

use bytemuck::{Pod, Zeroable};
use owo_engine_math::{Fixed, FxVec3, UnitFixed};

use crate::{
    FieldDiff, ReplayVerifyError, ReplayVerifyReport, SimDriver, SimHeader, Sphere, SurfaceTag,
    Tape, TapeBuilder, TapeError, Triangle, World, WorldDiff, diff_sim_header,
    sweep_sphere_triangle, verify_replay,
};

/// Canonical seed for the Core Parity Fixture golden `.tape` corpus (`"OWO_CORE"`).
pub const CORE_PARITY_SEED: u64 = 0x4F57_4F5F_434F_5245;

/// Canonical tick rate (Hz) for the Core Parity Fixture.
pub const CORE_PARITY_TICK_RATE_HZ: u16 = 60;

/// Canonical tick count for the golden Core Parity `.tape` (60 seconds @ 60 Hz).
pub const CORE_PARITY_DEFAULT_TICKS: u64 = 3_600;

/// Canonical 32-byte `map_hash` for the Core Parity Fixture (`CORE_PARITY_MAP_HASH`).
pub const CORE_PARITY_MAP_HASH: [u8; 32] = [
    0x4f, 0x57, 0x4f, 0x31, 0x63, 0x6f, 0x72, 0x65, 0x70, 0x61, 0x72, 0x69, 0x74, 0x79, 0x6d, 0x61,
    0x70, 0x76, 0x31, 0x00, 0xde, 0xad, 0xbe, 0xef, 0x13, 0x37, 0xca, 0xfe, 0xba, 0xbe, 0x42, 0x01,
];

/// Canonical 8-byte POD input frame for [`CoreParityWorld`].
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct CoreParityInput {
    pub buttons: u32,
    pub move_x: i16,
    pub move_y: i16,
}

impl CoreParityInput {
    /// Fixed byte width of an encoded [`CoreParityInput`].
    pub const BYTE_WIDTH: u16 = 8;

    /// Serialize into canonical 8-byte little-endian layout.
    #[inline]
    pub fn to_le_bytes(self) -> [u8; 8] {
        let b = self.buttons.to_le_bytes();
        let x = self.move_x.to_le_bytes();
        let y = self.move_y.to_le_bytes();
        [b[0], b[1], b[2], b[3], x[0], x[1], y[0], y[1]]
    }

    /// Deserialize from a canonical 8-byte little-endian slice.
    #[inline]
    pub fn from_le_bytes(bytes: &[u8]) -> Result<Self, TapeError> {
        if bytes.len() != 8 {
            return Err(TapeError::FrameLengthMismatch {
                expected: 8,
                actual: bytes.len(),
            });
        }
        Ok(Self {
            buttons: u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
            move_x: i16::from_le_bytes([bytes[4], bytes[5]]),
            move_y: i16::from_le_bytes([bytes[6], bytes[7]]),
        })
    }
}

/// Deterministic Core Parity Fixture [`World`] exercising `SimHeader`, `RngState`,
/// `owo_engine_math` (`Fixed`, `FxVec3`), `sweep_sphere_triangle` collision, and gameplay state.
///
/// Layout: `#[repr(C)]`, zero padding bytes, `SimHeader` at offset `0`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
pub struct CoreParityWorld {
    pub header: SimHeader,
    pub pos_x: i64,
    pub pos_y: i64,
    pub pos_z: i64,
    pub vel_x: i32,
    pub vel_y: i32,
    pub vel_z: i32,
    pub contact_count: u32,
    pub last_toi_raw: i32,
    pub last_surface_tag: u32,
    pub score: u32,
    pub energy: u32,
    pub last_buttons: u32,
    pub rng_digest: u32,
}

impl CoreParityWorld {
    /// Construct a fresh [`CoreParityWorld`] at tick 0.
    pub fn new(world_seed: u64, map_hash: [u8; 32]) -> Self {
        Self {
            header: SimHeader::new(world_seed, map_hash),
            pos_x: 0,
            pos_y: i64::from(Fixed::from_int(2).to_bits()),
            pos_z: 0,
            vel_x: 0,
            vel_y: 0,
            vel_z: 0,
            contact_count: 0,
            last_toi_raw: UnitFixed::ONE.to_bits(),
            last_surface_tag: 0,
            score: 0,
            energy: 1_000,
            last_buttons: 0,
            rng_digest: 0,
        }
    }
}

fn parity_floor_triangle() -> Triangle {
    let a = FxVec3::new(Fixed::from_int(-8), Fixed::ZERO, Fixed::from_int(-8));
    let b = FxVec3::new(Fixed::from_int(8), Fixed::ZERO, Fixed::from_int(-8));
    let c = FxVec3::new(Fixed::from_int(0), Fixed::from_int(1), Fixed::from_int(8));
    Triangle::new(a, b, c, SurfaceTag::Ground)
}

const fn surface_tag_code(tag: SurfaceTag) -> u32 {
    match tag {
        SurfaceTag::Ground => 1,
        SurfaceTag::Rock => 2,
        SurfaceTag::Sand => 3,
        SurfaceTag::Mud => 4,
        SurfaceTag::Snow => 5,
        SurfaceTag::Ice => 6,
        SurfaceTag::Wood => 7,
    }
}

impl World for CoreParityWorld {
    type Input = CoreParityInput;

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

        // 1. RNG subsystem: deterministic ChaCha8 draw folded into digest & micro-impulse.
        let rng_word = self.header.rng_state.next_u32();
        self.rng_digest = self.rng_digest.rotate_left(5) ^ rng_word;

        // 2. Physics subsystem: integer fixed-point damping, gravity, and jump impulse.
        let boost: i32 = if (input.buttons & 1) != 0 { 2 } else { 1 };
        let accel_x = i32::from(input.move_x).saturating_mul(boost);
        let accel_z = i32::from(input.move_y).saturating_mul(boost);

        self.vel_x = (self.vel_x - (self.vel_x >> 4)).saturating_add(accel_x >> 3);
        self.vel_z = (self.vel_z - (self.vel_z >> 4)).saturating_add(accel_z >> 3);

        // Gravity in Q16.16 raw units (~-0.025 per tick) + jump impulse on button bit 1 rising edge.
        let rising_edge = input.buttons & !self.last_buttons;
        if (rising_edge & 2) != 0 && self.energy >= 20 {
            self.vel_y = self
                .vel_y
                .saturating_add(Fixed::from_bits(16_384).to_bits());
            self.energy = self.energy.saturating_sub(20);
        } else {
            self.energy = (self.energy.saturating_add(1)).min(1_000);
        }
        self.vel_y = self.vel_y.saturating_sub(1_638);

        // 3. Collision subsystem: bounded swept-sphere query against the deterministic ramp triangle.
        let clamped_x = self.pos_x.clamp(
            i64::from(Fixed::from_int(-6).to_bits()),
            i64::from(Fixed::from_int(6).to_bits()),
        );
        let clamped_y = self.pos_y.clamp(
            i64::from(Fixed::from_int(-2).to_bits()),
            i64::from(Fixed::from_int(6).to_bits()),
        );
        let clamped_z = self.pos_z.clamp(
            i64::from(Fixed::from_int(-6).to_bits()),
            i64::from(Fixed::from_int(6).to_bits()),
        );

        let center = FxVec3::new(
            Fixed::from_bits(i32::try_from(clamped_x).unwrap_or(0)),
            Fixed::from_bits(i32::try_from(clamped_y).unwrap_or(0)),
            Fixed::from_bits(i32::try_from(clamped_z).unwrap_or(0)),
        );
        let delta = FxVec3::new(
            Fixed::from_bits(self.vel_x >> 4),
            Fixed::from_bits(self.vel_y >> 4),
            Fixed::from_bits(self.vel_z >> 4),
        );
        let sphere = Sphere {
            center,
            radius: Fixed::from_bits(32_768), // 0.5 units
        };
        let tri = parity_floor_triangle();
        if let Some(hit) = sweep_sphere_triangle(sphere, delta, tri) {
            self.contact_count = self.contact_count.wrapping_add(1);
            self.last_toi_raw = hit.toi.to_bits();
            self.last_surface_tag = surface_tag_code(hit.surface);
            if self.vel_y < 0 {
                self.vel_y = -(self.vel_y >> 1);
            }
        } else {
            self.last_toi_raw = UnitFixed::ONE.to_bits();
        }

        // Integrate position and wrap gently inside arena bounds to keep trajectories active.
        self.pos_x = self.pos_x.wrapping_add(i64::from(self.vel_x));
        self.pos_y = self.pos_y.wrapping_add(i64::from(self.vel_y));
        self.pos_z = self.pos_z.wrapping_add(i64::from(self.vel_z));
        let min_y = i64::from(Fixed::from_bits(16_384).to_bits());
        if self.pos_y < min_y {
            self.pos_y = min_y;
            if self.vel_y < 0 {
                self.vel_y = 0;
            }
        }

        // 4. Gameplay subsystem: deterministic score & button history.
        self.score = self
            .score
            .wrapping_add(rising_edge.count_ones())
            .wrapping_add(u32::from(self.last_surface_tag == 1 && (rng_word & 7) == 0));
        self.last_buttons = input.buttons;
    }
}

impl WorldDiff for CoreParityWorld {
    fn diff_fields(&self, other: &Self) -> Vec<FieldDiff> {
        let mut diffs = Vec::new();
        diff_sim_header(&self.header, &other.header, &mut diffs);
        if self.pos_x != other.pos_x {
            diffs.push(FieldDiff {
                system: "physics",
                field: "pos_x",
                expected: self.pos_x.to_string(),
                actual: other.pos_x.to_string(),
            });
        }
        if self.pos_y != other.pos_y {
            diffs.push(FieldDiff {
                system: "physics",
                field: "pos_y",
                expected: self.pos_y.to_string(),
                actual: other.pos_y.to_string(),
            });
        }
        if self.pos_z != other.pos_z {
            diffs.push(FieldDiff {
                system: "physics",
                field: "pos_z",
                expected: self.pos_z.to_string(),
                actual: other.pos_z.to_string(),
            });
        }
        if self.vel_x != other.vel_x {
            diffs.push(FieldDiff {
                system: "physics",
                field: "vel_x",
                expected: self.vel_x.to_string(),
                actual: other.vel_x.to_string(),
            });
        }
        if self.vel_y != other.vel_y {
            diffs.push(FieldDiff {
                system: "physics",
                field: "vel_y",
                expected: self.vel_y.to_string(),
                actual: other.vel_y.to_string(),
            });
        }
        if self.vel_z != other.vel_z {
            diffs.push(FieldDiff {
                system: "physics",
                field: "vel_z",
                expected: self.vel_z.to_string(),
                actual: other.vel_z.to_string(),
            });
        }
        if self.contact_count != other.contact_count {
            diffs.push(FieldDiff {
                system: "collision",
                field: "contact_count",
                expected: self.contact_count.to_string(),
                actual: other.contact_count.to_string(),
            });
        }
        if self.last_toi_raw != other.last_toi_raw {
            diffs.push(FieldDiff {
                system: "collision",
                field: "last_toi_raw",
                expected: self.last_toi_raw.to_string(),
                actual: other.last_toi_raw.to_string(),
            });
        }
        if self.last_surface_tag != other.last_surface_tag {
            diffs.push(FieldDiff {
                system: "collision",
                field: "last_surface_tag",
                expected: self.last_surface_tag.to_string(),
                actual: other.last_surface_tag.to_string(),
            });
        }
        if self.score != other.score {
            diffs.push(FieldDiff {
                system: "gameplay",
                field: "score",
                expected: self.score.to_string(),
                actual: other.score.to_string(),
            });
        }
        if self.energy != other.energy {
            diffs.push(FieldDiff {
                system: "gameplay",
                field: "energy",
                expected: self.energy.to_string(),
                actual: other.energy.to_string(),
            });
        }
        if self.last_buttons != other.last_buttons {
            diffs.push(FieldDiff {
                system: "gameplay",
                field: "last_buttons",
                expected: format!("0x{:08x}", self.last_buttons),
                actual: format!("0x{:08x}", other.last_buttons),
            });
        }
        if self.rng_digest != other.rng_digest {
            diffs.push(FieldDiff {
                system: "rng",
                field: "rng_digest",
                expected: format!("0x{:08x}", self.rng_digest),
                actual: format!("0x{:08x}", other.rng_digest),
            });
        }
        diffs
    }
}

/// Record a deterministic [`CoreParityWorld`] replay `.tape` with realistic RLE input holds.
pub fn record_core_parity_tape(
    world_seed: u64,
    map_hash: [u8; 32],
    tick_rate_hz: u16,
    total_ticks: u64,
) -> Result<Tape, ReplayVerifyError> {
    let mut driver = SimDriver::new(
        CoreParityWorld::new(world_seed, map_hash),
        CoreParityInput::default(),
    )?;
    let mut builder = TapeBuilder::new(
        tick_rate_hz,
        CoreParityInput::BYTE_WIDTH,
        world_seed,
        map_hash,
    )?;

    let mut prng = world_seed ^ 0x9E37_79B9_7F4A_7C15;
    let mut current_input = CoreParityInput::default();
    let mut hold_remaining = 0u64;

    for _ in 0..total_ticks {
        if hold_remaining == 0 {
            prng = prng
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            hold_remaining = 5 + ((prng >> 56) % 13);
            let buttons = u32::try_from((prng >> 32) & 0x0F).unwrap_or(0);
            let mx_raw = u16::try_from((prng >> 16) & 0x0FFF).unwrap_or(0);
            let my_raw = u16::try_from(prng & 0x0FFF).unwrap_or(0);
            let move_x = i16::try_from(i32::from(mx_raw) - 2048).unwrap_or(0);
            let move_y = i16::try_from(i32::from(my_raw) - 2048).unwrap_or(0);
            current_input = CoreParityInput {
                buttons,
                move_x,
                move_y,
            };
        }
        hold_remaining -= 1;

        driver.set_input(current_input);
        driver.try_tick()?;
        builder.push_frame(&current_input.to_le_bytes())?;
    }

    Ok(builder.finish(driver.chain_hash()))
}

/// Replay and verify a [`Tape`] against [`CoreParityWorld`].
pub fn verify_core_parity_tape(tape: &Tape) -> Result<ReplayVerifyReport, ReplayVerifyError> {
    if tape.header().input_bytes != CoreParityInput::BYTE_WIDTH {
        return Err(ReplayVerifyError::Tape(TapeError::FrameLengthMismatch {
            expected: usize::from(CoreParityInput::BYTE_WIDTH),
            actual: usize::from(tape.header().input_bytes),
        }));
    }
    verify_replay(tape, CoreParityWorld::new, CoreParityInput::from_le_bytes)
}
