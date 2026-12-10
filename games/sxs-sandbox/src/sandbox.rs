//! Deterministic SxS sandbox modes (`FreeRoam`, `Checkpoint`, `Jump`, `RockCrawl`),
//! Layer 3 Rhai (`no_float`) presets (`rock_crawler.rhai`, `dune_runner.rhai`), and
//! [`SxsSandboxSession`] bridging [`SimDriver`] + [`ScriptRuntime`] + [`SxsHudTelemetry`].

use core::fmt;
use std::sync::Arc;

use bytemuck::{Pod, Zeroable};
use owo_engine_math::{Fixed, FxQuat, WorldCoord, WorldVec3, isqrt_u64};
use owo_engine_script::{
    CommandBatch, CommandBufferLimits, FaultPolicy, HookInvocation, OrderedMap, ReloadApplied,
    ReloadStageOutcome, ScriptError, ScriptId, ScriptLimits, ScriptQueryView, ScriptRuntime,
    ScriptedInput,
};
#[cfg(not(target_arch = "wasm32"))]
use owo_engine_script::{FileHotReloader, FileReloadReport};
use owo_engine_sim::{
    DrivetrainMode, DualBroadphase, SimDriver, SimError, SimHeader, StaticBvh, SxsConfig,
    TickReceipt, World,
};

/// Errors returned by [`SxsSandboxSession`] operations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SxsSandboxError {
    /// Scripting runtime error (compile, eval, or limit fault).
    Script(ScriptError),
    /// Deterministic simulation driver error.
    Sim(SimError),
}

impl fmt::Display for SxsSandboxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Script(e) => write!(f, "sxs script error: {e}"),
            Self::Sim(e) => write!(f, "sxs sim error: {e}"),
        }
    }
}

impl core::error::Error for SxsSandboxError {}

impl From<ScriptError> for SxsSandboxError {
    fn from(value: ScriptError) -> Self {
        Self::Script(value)
    }
}

impl From<SimError> for SxsSandboxError {
    fn from(value: SimError) -> Self {
        Self::Sim(value)
    }
}

use crate::biomes::{BIOME_ZONES, BiomeId, biome_at_world_pos};
use crate::hud::{SXS_HUD_SCRIPT_USER_SLOT_START, SxsHudTelemetry};
use crate::script_api::{
    CMD_BONUS_SCORE, CMD_HUD_USER, CMD_SET_DRIVETRAIN, CMD_SET_MODE, CMD_SET_TUNING,
    MAX_SCRIPT_BONUS_DELTA, SXS_PRESET_SCRIPT_ID, apply_sxs_tuning_payload, get_int,
    populate_sxs_query_view, register_sxs_rhai_api,
};
use crate::sim::{DEFAULT_SPAWN_Y, SxsCourseInput, SxsInput, SxsWorld};

/// Embedded Layer 3 Rhai (`no_float`) Rock Crawler tuning preset.
pub const ROCK_CRAWLER_RHAI: &str = include_str!("../scripts/rock_crawler.rhai");
/// Embedded Layer 3 Rhai (`no_float`) Dune Runner tuning preset.
pub const DUNE_RUNNER_RHAI: &str = include_str!("../scripts/dune_runner.rhai");

/// Selectable SxS sandbox gameplay mode.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SandboxMode {
    #[default]
    FreeRoam = 0,
    Checkpoint = 1,
    Jump = 2,
    RockCrawl = 3,
}

impl SandboxMode {
    /// Numeric discriminant (`0..=3`).
    #[inline]
    pub const fn to_u8(self) -> u8 {
        self as u8
    }

    /// Decode from numeric discriminant (`0..=3`).
    #[inline]
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::FreeRoam),
            1 => Some(Self::Checkpoint),
            2 => Some(Self::Jump),
            3 => Some(Self::RockCrawl),
            _ => None,
        }
    }
}

/// Built-in SxS tuning preset identifier.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SxsPreset {
    #[default]
    Default = 0,
    RockCrawler = 1,
    DuneRunner = 2,
}

impl SxsPreset {
    /// Numeric discriminant (`0..=2`).
    #[inline]
    pub const fn to_u8(self) -> u8 {
        self as u8
    }

    /// Decode from numeric discriminant (`0..=2`).
    #[inline]
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Default),
            1 => Some(Self::RockCrawler),
            2 => Some(Self::DuneRunner),
            _ => None,
        }
    }

    /// Embedded Layer 3 Rhai source for this preset.
    #[inline]
    pub const fn rhai_source(self) -> &'static str {
        match self {
            Self::Default => {
                "fn on_init(q, cmds) { cmds.emit(\"sxs.set_tuning\", #{ preset_id: sxs_preset_default(), drivetrain: sxs_drivetrain_4wd() }); }"
            }
            Self::RockCrawler => ROCK_CRAWLER_RHAI,
            Self::DuneRunner => DUNE_RUNNER_RHAI,
        }
    }
}

/// Deterministic checkpoint gate in XZ world-meter coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SandboxCheckpoint {
    pub id: u16,
    pub x_m: i32,
    pub z_m: i32,
    pub radius_m: i32,
    pub biome: BiomeId,
}

/// Default 4-checkpoint sandbox course aligned with the 4-biome layout along `+Z`.
pub fn default_sandbox_checkpoints() -> Vec<SandboxCheckpoint> {
    BIOME_ZONES
        .iter()
        .enumerate()
        .map(|(i, zone)| SandboxCheckpoint {
            id: u16::try_from(i).unwrap_or(0),
            x_m: zone.center_x,
            z_m: zone.min_z + 16,
            radius_m: 12,
            biome: zone.id,
        })
        .collect()
}

/// 80-byte zero-padding `#[repr(C)]` POD state for sandbox modes, scoring, and checkpoint timing.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct SandboxModeState {
    pub run_start_tick: u64,
    pub launch_x_bits: i64,
    pub launch_z_bits: i64,
    pub score: i32,
    pub script_bonus_score: i32,
    pub last_split_ticks: u32,
    pub best_lap_ticks: u32,
    pub current_air_ticks: u32,
    pub best_air_ticks: u32,
    pub last_jump_dist_mm: i32,
    pub best_jump_dist_mm: i32,
    pub rock_crawl_ticks: u32,
    pub rock_crawl_faults: u32,
    pub tuning_generation: u32,
    pub checkpoint_index: u16,
    pub checkpoint_total: u16,
    pub lap_count: u16,
    pub rock_gates_cleared: u16,
    pub mode: u8,
    pub active_preset: u8,
    pub active_biome: u8,
    pub airborne: u8,
}

const _: () = assert!(core::mem::size_of::<SandboxModeState>() == 80);

impl SandboxModeState {
    /// Combined deterministic score (core mode score + bounded script bonus).
    #[inline]
    pub const fn total_score(&self) -> i32 {
        self.score.saturating_add(self.script_bonus_score)
    }

    /// Active [`SandboxMode`] (falls back to `FreeRoam` on out-of-range discriminants).
    #[inline]
    pub const fn sandbox_mode(&self) -> SandboxMode {
        match SandboxMode::from_u8(self.mode) {
            Some(m) => m,
            None => SandboxMode::FreeRoam,
        }
    }

    /// Active [`SxsPreset`] (falls back to `Default` on out-of-range discriminants).
    #[inline]
    pub const fn preset(&self) -> SxsPreset {
        match SxsPreset::from_u8(self.active_preset) {
            Some(p) => p,
            None => SxsPreset::Default,
        }
    }
}

/// 392-byte zero-padding `#[repr(C)]` POD world embedding [`SxsWorld`] at byte offset `0`,
/// [`SandboxModeState`], and the 4 script-owned HUD telemetry slots (`User12..User15`).
///
/// Hashing `SxsSandboxWorld` via [`SimDriver`] captures vehicle physics, active mode/preset,
/// checkpoint splits, jump records, rock-crawl gates, and custom HUD slots atomically.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
pub struct SxsSandboxWorld {
    /// Core 4-wheel SxS simulation world (`SimHeader` at byte offset `0`, 296 bytes).
    pub sxs: SxsWorld,
    /// Deterministic sandbox mode, scoring, and checkpoint timing state (80 bytes).
    pub sandbox: SandboxModeState,
    /// Script-writable custom HUD telemetry slots (`User12..User15`, 16 bytes).
    pub hud_script_slots: [i32; 4],
}

const _: () = assert!(core::mem::size_of::<SxsSandboxWorld>() == 392);
const _: () = assert!(core::mem::offset_of!(SxsSandboxWorld, sxs) == 0);

impl SxsSandboxWorld {
    /// Construct a fresh `SxsSandboxWorld` at `(0, DEFAULT_SPAWN_Y, 0)` with identity orientation.
    pub fn new(world_seed: u64, map_hash: [u8; 32], checkpoint_total: u16) -> Self {
        Self::at(
            world_seed,
            map_hash,
            WorldVec3::new(WorldCoord::ZERO, DEFAULT_SPAWN_Y, WorldCoord::ZERO),
            FxQuat::IDENTITY,
            checkpoint_total,
        )
    }

    /// Construct a fresh `SxsSandboxWorld` at an explicit `position` and `orientation`.
    pub fn at(
        world_seed: u64,
        map_hash: [u8; 32],
        position: WorldVec3,
        orientation: FxQuat,
        checkpoint_total: u16,
    ) -> Self {
        let sxs = SxsWorld::at(world_seed, map_hash, position, orientation);
        let biome = biome_at_world_pos(position);
        Self {
            sxs,
            sandbox: SandboxModeState {
                checkpoint_total,
                active_biome: biome as u8,
                ..SandboxModeState::default()
            },
            hud_script_slots: [0; 4],
        }
    }

    fn apply_mode_switch(&mut self, next: SandboxMode) {
        let next_u8 = next.to_u8();
        if self.sandbox.mode != next_u8 {
            self.sandbox.mode = next_u8;
            self.sandbox.run_start_tick = self.sxs.header.tick_count;
            self.sandbox.checkpoint_index = 0;
            self.sandbox.last_split_ticks = 0;
        }
    }

    fn apply_command_batch(&mut self, batch: &CommandBatch) {
        for stamped in batch.iter() {
            let cmd = &stamped.command;
            match cmd.kind.as_str() {
                CMD_SET_TUNING => {
                    if let Some(raw_dt) = get_int(&cmd.payload, "drivetrain")
                        && let Ok(dt_u8) = u8::try_from(raw_dt)
                        && let Some(dt) = DrivetrainMode::from_u8(dt_u8)
                    {
                        self.sxs.set_drivetrain_mode(dt);
                    }
                    if let Some(raw_p) = get_int(&cmd.payload, "preset_id")
                        && let Ok(p_u8) = u8::try_from(raw_p)
                        && SxsPreset::from_u8(p_u8).is_some()
                    {
                        self.sandbox.active_preset = p_u8;
                    }
                    self.sandbox.tuning_generation =
                        self.sandbox.tuning_generation.saturating_add(1);
                }
                CMD_SET_DRIVETRAIN => {
                    if let Some(raw_dt) = get_int(&cmd.payload, "drivetrain")
                        && let Ok(dt_u8) = u8::try_from(raw_dt)
                        && let Some(dt) = DrivetrainMode::from_u8(dt_u8)
                    {
                        self.sxs.set_drivetrain_mode(dt);
                    }
                }
                CMD_SET_MODE => {
                    if let Some(raw_mode) = get_int(&cmd.payload, "mode")
                        && let Ok(m_u8) = u8::try_from(raw_mode)
                        && let Some(mode) = SandboxMode::from_u8(m_u8)
                    {
                        self.apply_mode_switch(mode);
                    }
                }
                CMD_HUD_USER => {
                    if let (Some(slot), Some(val)) = (
                        get_int(&cmd.payload, "slot"),
                        get_int(&cmd.payload, "value"),
                    ) && let Ok(slot_usize) = usize::try_from(slot)
                        && let Some(offset) = slot_usize.checked_sub(SXS_HUD_SCRIPT_USER_SLOT_START)
                        && offset < self.hud_script_slots.len()
                    {
                        let clamped = val.clamp(i64::from(i32::MIN), i64::from(i32::MAX));
                        self.hud_script_slots[offset] = i32::try_from(clamped).unwrap_or(0);
                    }
                }
                CMD_BONUS_SCORE => {
                    if let Some(delta) = get_int(&cmd.payload, "delta") {
                        let bounded = delta.clamp(-MAX_SCRIPT_BONUS_DELTA, MAX_SCRIPT_BONUS_DELTA);
                        let delta_i32 = i32::try_from(bounded).unwrap_or(0);
                        self.sandbox.script_bonus_score =
                            self.sandbox.script_bonus_score.saturating_add(delta_i32);
                    }
                }
                _ => {}
            }
        }
    }

    fn update_sandbox_modes(
        &mut self,
        checkpoints: &[SandboxCheckpoint],
        config: &SxsConfig,
        was_grounded_count: usize,
    ) {
        let pos = self.sxs.chassis.position();
        self.sandbox.active_biome = biome_at_world_pos(pos) as u8;
        self.sandbox.checkpoint_total = u16::try_from(checkpoints.len()).unwrap_or(u16::MAX);

        let grounded_count = self.sxs.wheels.iter().filter(|w| w.grounded != 0).count();

        // Track airborne / jump telemetry in every mode so mid-jump mode switches never desync.
        if grounded_count == 0 {
            if self.sandbox.airborne == 0 {
                self.sandbox.airborne = 1;
                self.sandbox.current_air_ticks = 1;
                self.sandbox.launch_x_bits = pos.x.to_bits();
                self.sandbox.launch_z_bits = pos.z.to_bits();
            } else {
                self.sandbox.current_air_ticks = self.sandbox.current_air_ticks.saturating_add(1);
            }
        } else {
            if self.sandbox.airborne != 0 && self.sandbox.current_air_ticks > 0 {
                let air_ticks = self.sandbox.current_air_ticks;
                let dist_mm = horizontal_dist_mm(
                    self.sandbox.launch_x_bits,
                    self.sandbox.launch_z_bits,
                    pos.x.to_bits(),
                    pos.z.to_bits(),
                );
                self.sandbox.last_jump_dist_mm = dist_mm;
                if dist_mm > self.sandbox.best_jump_dist_mm {
                    self.sandbox.best_jump_dist_mm = dist_mm;
                }
                if air_ticks > self.sandbox.best_air_ticks {
                    self.sandbox.best_air_ticks = air_ticks;
                }
                if self.sandbox.sandbox_mode() == SandboxMode::Jump {
                    let air_pts = i32::try_from(air_ticks)
                        .unwrap_or(i32::MAX)
                        .saturating_mul(10);
                    let dist_pts = dist_mm / 100;
                    self.sandbox.score = self
                        .sandbox
                        .score
                        .saturating_add(air_pts)
                        .saturating_add(dist_pts);
                }
            }
            self.sandbox.airborne = 0;
            self.sandbox.current_air_ticks = 0;
        }

        match self.sandbox.sandbox_mode() {
            SandboxMode::Checkpoint => {
                if !checkpoints.is_empty() {
                    let idx = usize::from(self.sandbox.checkpoint_index) % checkpoints.len();
                    let cp = checkpoints[idx];
                    if within_checkpoint(pos, cp) {
                        let tick = self.sxs.header.tick_count;
                        let split = tick.saturating_sub(self.sandbox.run_start_tick);
                        self.sandbox.last_split_ticks = u32::try_from(split).unwrap_or(u32::MAX);
                        self.sandbox.score = self.sandbox.score.saturating_add(500);

                        let next_idx = idx + 1;
                        if next_idx >= checkpoints.len() {
                            self.sandbox.checkpoint_index = 0;
                            self.sandbox.lap_count = self.sandbox.lap_count.saturating_add(1);
                            let lap_ticks = self.sandbox.last_split_ticks;
                            if lap_ticks > 0
                                && (self.sandbox.best_lap_ticks == 0
                                    || lap_ticks < self.sandbox.best_lap_ticks)
                            {
                                self.sandbox.best_lap_ticks = lap_ticks;
                            }
                            self.sandbox.run_start_tick = tick;
                            self.sandbox.score = self.sandbox.score.saturating_add(1_000);
                        } else {
                            self.sandbox.checkpoint_index = u16::try_from(next_idx).unwrap_or(0);
                        }
                    }
                }
            }
            SandboxMode::RockCrawl => {
                // Controlled low-speed crawling with grounded wheels and articulation.
                let hit_bump_stop = self.sxs.wheels.iter().any(|w| {
                    w.grounded != 0 && Fixed::from_bits(w.compression) >= config.bump_stop_start
                });
                if hit_bump_stop && was_grounded_count < 4 {
                    self.sandbox.rock_crawl_faults =
                        self.sandbox.rock_crawl_faults.saturating_add(1);
                }
                if grounded_count >= 2 {
                    self.sandbox.rock_crawl_ticks = self.sandbox.rock_crawl_ticks.saturating_add(1);
                    let min_c = self
                        .sxs
                        .wheels
                        .iter()
                        .map(|w| Fixed::from_bits(w.compression))
                        .fold(Fixed::MAX, Fixed::min);
                    let max_c = self
                        .sxs
                        .wheels
                        .iter()
                        .map(|w| Fixed::from_bits(w.compression))
                        .fold(Fixed::ZERO, Fixed::max);
                    let articulation_delta = max_c.saturating_sub(min_c);
                    // Award steady crawl points every 10 ticks; extra bonus for active articulation.
                    if self.sandbox.rock_crawl_ticks.is_multiple_of(10) {
                        let pts = if articulation_delta > Fixed::from_bits(1_311) {
                            15
                        } else {
                            5
                        };
                        self.sandbox.score = self.sandbox.score.saturating_add(pts);
                    }
                    // Clear a rock gate every 30 crawl ticks.
                    if self.sandbox.rock_crawl_ticks.is_multiple_of(30) {
                        self.sandbox.rock_gates_cleared =
                            self.sandbox.rock_gates_cleared.saturating_add(1);
                    }
                }
            }
            SandboxMode::Jump | SandboxMode::FreeRoam => {}
        }
    }
}

/// Per-tick native input bundle for [`SxsSandboxWorld`].
#[derive(Clone, Debug)]
pub struct SxsSandboxStepInput {
    pub course: SxsCourseInput,
    pub checkpoints: Arc<[SandboxCheckpoint]>,
    pub requested_mode: Option<SandboxMode>,
    pub init_commands: CommandBatch,
}

impl World for SxsSandboxWorld {
    type Input = ScriptedInput<SxsSandboxStepInput>;

    #[inline]
    fn header(&self) -> &SimHeader {
        &self.sxs.header
    }

    #[inline]
    fn header_mut(&mut self) -> &mut SimHeader {
        &mut self.sxs.header
    }

    fn step(&mut self, scripted: &Self::Input) {
        let was_grounded = self.sxs.wheels.iter().filter(|w| w.grounded != 0).count();

        if let Some(mode) = scripted.input.requested_mode {
            self.apply_mode_switch(mode);
        }
        self.apply_command_batch(&scripted.input.init_commands);
        self.apply_command_batch(&scripted.commands);

        let broadphase = DualBroadphase::static_only(&scripted.input.course.bvh);
        let _ = self.sxs.step_on_broadphase(
            &scripted.input.course.input,
            &scripted.input.course.config,
            &broadphase,
            scripted.input.course.bvh_origin,
        );

        self.update_sandbox_modes(
            &scripted.input.checkpoints,
            &scripted.input.course.config,
            was_grounded,
        );
    }
}

/// Receipt returned after [`SxsSandboxSession::step_tick`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SxsSandboxTickReport {
    pub tick_receipt: TickReceipt,
    pub commands_emitted: usize,
    pub script_ops: u64,
    pub hot_swaps_applied: usize,
    pub checkpoint_crossed: bool,
}

/// High-level Layer 2 SxS Sandbox session combining [`SimDriver<SxsSandboxWorld>`],
/// [`ScriptRuntime`] (with SxS Rhai API + `SCRP-05` hot-reload), active [`SxsConfig`],
/// and post-commit read-only [`SxsHudTelemetry`].
pub struct SxsSandboxSession {
    driver: SimDriver<SxsSandboxWorld>,
    runtime: ScriptRuntime,
    preset_script_id: ScriptId,
    config: SxsConfig,
    checkpoints: Arc<[SandboxCheckpoint]>,
    pending_mode: Option<SandboxMode>,
    pending_init_commands: CommandBatch,
    pending_checkpoint_event: Option<OrderedMap>,
    cumulative_script_faults: u32,
    hud: SxsHudTelemetry,
}

impl SxsSandboxSession {
    /// Construct a new sandbox session with the default 4-biome checkpoint course and `preset`.
    pub fn new(
        world_seed: u64,
        map_hash: [u8; 32],
        preset: SxsPreset,
        initial_bvh: Arc<StaticBvh>,
    ) -> Result<Self, SxsSandboxError> {
        Self::with_spawn_and_checkpoints(
            world_seed,
            map_hash,
            WorldVec3::new(WorldCoord::ZERO, DEFAULT_SPAWN_Y, WorldCoord::ZERO),
            FxQuat::IDENTITY,
            preset,
            default_sandbox_checkpoints(),
            initial_bvh,
        )
    }

    /// Construct a sandbox session with explicit spawn transform, checkpoint course, and `preset`.
    pub fn with_spawn_and_checkpoints(
        world_seed: u64,
        map_hash: [u8; 32],
        position: WorldVec3,
        orientation: FxQuat,
        preset: SxsPreset,
        checkpoints: Vec<SandboxCheckpoint>,
        initial_bvh: Arc<StaticBvh>,
    ) -> Result<Self, SxsSandboxError> {
        let mut runtime =
            ScriptRuntime::new(ScriptLimits::default(), CommandBufferLimits::default())?
                .with_fault_policy(FaultPolicy::Quarantine);
        register_sxs_rhai_api(runtime.host_mut());

        let preset_script_id = ScriptId::try_new(SXS_PRESET_SCRIPT_ID)?;
        runtime.register_script(preset_script_id.clone(), preset.rhai_source())?;

        let cp_total = u16::try_from(checkpoints.len()).unwrap_or(u16::MAX);
        let mut world = SxsSandboxWorld::at(world_seed, map_hash, position, orientation, cp_total);
        let mut config = SxsConfig::default();

        // Dispatch initial `on_init` hook to seed SxS tuning + initial HUD slots before tick 0.
        let init_query = ScriptQueryView::from_world(&world, populate_sxs_query_view);
        let init_report = runtime.dispatch_hook(&HookInvocation::Init, &init_query)?;
        for stamped in init_report.commands.iter() {
            if stamped.command.kind == CMD_SET_TUNING {
                let _ = apply_sxs_tuning_payload(&stamped.command.payload, &mut config);
            }
        }
        world.apply_command_batch(&init_report.commands);

        let checkpoints_arc: Arc<[SandboxCheckpoint]> = Arc::from(checkpoints);
        let initial_input = ScriptedInput {
            input: SxsSandboxStepInput {
                course: SxsCourseInput {
                    input: SxsInput::default(),
                    config,
                    bvh: initial_bvh,
                    bvh_origin: WorldVec3::ZERO,
                },
                checkpoints: Arc::clone(&checkpoints_arc),
                requested_mode: None,
                init_commands: CommandBatch::default(),
            },
            commands: CommandBatch::default(),
        };

        let driver = SimDriver::new(world, initial_input)?;
        let hud = SxsHudTelemetry::from_committed(driver.world(), driver.chain_hash(), 0);

        Ok(Self {
            driver,
            runtime,
            preset_script_id,
            config,
            checkpoints: checkpoints_arc,
            pending_mode: None,
            pending_init_commands: CommandBatch::default(),
            pending_checkpoint_event: None,
            cumulative_script_faults: 0,
            hud,
        })
    }

    /// Read-only access to the underlying [`SimDriver<SxsSandboxWorld>`].
    #[inline]
    pub const fn driver(&self) -> &SimDriver<SxsSandboxWorld> {
        &self.driver
    }

    /// Read-only access to the committed [`SxsSandboxWorld`].
    #[inline]
    pub fn world(&self) -> &SxsSandboxWorld {
        self.driver.world()
    }

    /// Read-only access to the active [`SxsConfig`] tuning parameters.
    #[inline]
    pub const fn config(&self) -> &SxsConfig {
        &self.config
    }

    /// Read-only access to the [`ScriptRuntime`].
    #[inline]
    pub const fn runtime(&self) -> &ScriptRuntime {
        &self.runtime
    }

    /// Read-only access to the committed `Int32Array` [`SxsHudTelemetry`] snapshot.
    #[inline]
    pub const fn hud(&self) -> &SxsHudTelemetry {
        &self.hud
    }

    /// Canonical [`ScriptId`] of the active preset script.
    #[inline]
    pub fn preset_script_id(&self) -> &ScriptId {
        &self.preset_script_id
    }

    /// Queue a sandbox mode switch to apply deterministically on the next tick.
    pub fn set_mode(&mut self, mode: SandboxMode) {
        self.pending_mode = Some(mode);
    }

    /// Stage a hot-reload candidate for the active preset script without disrupting LKG AST.
    pub fn stage_preset_reload(&mut self, source: &str) -> Result<ReloadStageOutcome, ScriptError> {
        self.runtime
            .stage_reload(self.preset_script_id.clone(), source)
    }

    /// Switch to a built-in [`SxsPreset`] cleanly between ticks, immediately updating [`SxsConfig`].
    pub fn switch_preset(&mut self, preset: SxsPreset) -> Result<ReloadStageOutcome, ScriptError> {
        let outcome = self.stage_preset_reload(preset.rhai_source())?;
        if matches!(outcome, ReloadStageOutcome::Staged { .. }) {
            let _ = self.apply_pending_reloads()?;
        }
        Ok(outcome)
    }

    /// Apply any staged hot-reload swaps between ticks and run `on_init` on swapped scripts.
    pub fn apply_pending_reloads(&mut self) -> Result<Vec<ReloadApplied>, ScriptError> {
        let applied = self.runtime.apply_pending_swaps();
        if !applied.is_empty() {
            let query = ScriptQueryView::from_driver(&self.driver, populate_sxs_query_view);
            let report = self.runtime.dispatch_hook(&HookInvocation::Init, &query)?;
            let faults = self.runtime.last_tick_faults().len();
            self.cumulative_script_faults = self
                .cumulative_script_faults
                .saturating_add(u32::try_from(faults).unwrap_or(u32::MAX));
            self.apply_tuning_commands(&report.commands);
            self.merge_pending_init_commands(report.commands);
        }
        Ok(applied)
    }

    /// Poll a native [`FileHotReloader`] between ticks, preserving LKG AST on broken edits and
    /// applying updated `on_init` tuning immediately when a valid swap commits.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn poll_file_reloader(
        &mut self,
        reloader: &mut FileHotReloader,
    ) -> Result<FileReloadReport, ScriptError> {
        let report = reloader.poll_and_swap(&mut self.runtime);
        if !report.applied.is_empty() {
            let query = ScriptQueryView::from_driver(&self.driver, populate_sxs_query_view);
            let init_report = self.runtime.dispatch_hook(&HookInvocation::Init, &query)?;
            let faults = self.runtime.last_tick_faults().len();
            self.cumulative_script_faults = self
                .cumulative_script_faults
                .saturating_add(u32::try_from(faults).unwrap_or(u32::MAX));
            self.apply_tuning_commands(&init_report.commands);
            self.merge_pending_init_commands(init_report.commands);
        }
        Ok(report)
    }

    /// Execute one deterministic sandbox tick:
    /// 1. Applies any pending between-tick hot-reload swaps.
    /// 2. Dispatches Layer 3 lifecycle hooks (`on_tick`, plus `on_checkpoint` if queued).
    /// 3. Applies any validated `"sxs.set_tuning"` updates to [`SxsConfig`].
    /// 4. Steps [`SimDriver<SxsSandboxWorld>`] atomically.
    /// 5. Recomputes read-only [`SxsHudTelemetry`] strictly from committed state + `chain_hash`.
    pub fn step_tick(
        &mut self,
        input: SxsInput,
        bvh: Arc<StaticBvh>,
    ) -> Result<SxsSandboxTickReport, SxsSandboxError> {
        let applied = self.apply_pending_reloads()?;
        let hot_swaps_applied = applied.len();

        let prev_cp = self.driver.world().sandbox.checkpoint_index;
        let prev_lap = self.driver.world().sandbox.lap_count;

        let mut invocations = Vec::with_capacity(2);
        if let Some(cp_event) = self.pending_checkpoint_event.take() {
            invocations.push(HookInvocation::Checkpoint(cp_event));
        }
        invocations.push(HookInvocation::Tick);

        let query = ScriptQueryView::from_driver(&self.driver, populate_sxs_query_view);
        let (commands, script_ops) = self.runtime.dispatch_hooks(&invocations, &query)?;
        let tick_faults = self.runtime.last_tick_faults().len();
        self.cumulative_script_faults = self
            .cumulative_script_faults
            .saturating_add(u32::try_from(tick_faults).unwrap_or(u32::MAX));

        self.apply_tuning_commands(&commands);

        let init_commands = std::mem::take(&mut self.pending_init_commands);
        let requested_mode = self.pending_mode.take();
        let commands_emitted = commands.len().saturating_add(init_commands.len());

        self.driver.set_input(ScriptedInput {
            input: SxsSandboxStepInput {
                course: SxsCourseInput {
                    input,
                    config: self.config,
                    bvh,
                    bvh_origin: WorldVec3::ZERO,
                },
                checkpoints: Arc::clone(&self.checkpoints),
                requested_mode,
                init_commands,
            },
            commands,
        });

        let tick_receipt = self.driver.try_tick()?;

        let post_world = self.driver.world();
        let checkpoint_crossed = post_world.sandbox.checkpoint_index != prev_cp
            || post_world.sandbox.lap_count != prev_lap;
        if checkpoint_crossed {
            let mut ev = OrderedMap::new();
            ev.insert(
                "checkpoint_idx".into(),
                i64::from(post_world.sandbox.checkpoint_index).into(),
            );
            ev.insert("lap".into(), i64::from(post_world.sandbox.lap_count).into());
            ev.insert(
                "split_ticks".into(),
                i64::from(post_world.sandbox.last_split_ticks).into(),
            );
            self.pending_checkpoint_event = Some(ev);
        }

        // Derive read-only Int32Array HUD strictly post-commit from SimDriver.
        self.hud = SxsHudTelemetry::from_committed(
            post_world,
            tick_receipt.chain_hash,
            self.cumulative_script_faults,
        );

        Ok(SxsSandboxTickReport {
            tick_receipt,
            commands_emitted,
            script_ops,
            hot_swaps_applied,
            checkpoint_crossed,
        })
    }

    fn apply_tuning_commands(&mut self, batch: &CommandBatch) {
        for stamped in batch.iter() {
            if stamped.command.kind == CMD_SET_TUNING {
                let _ = apply_sxs_tuning_payload(&stamped.command.payload, &mut self.config);
            }
        }
    }

    fn merge_pending_init_commands(&mut self, incoming: CommandBatch) {
        if self.pending_init_commands.is_empty() {
            self.pending_init_commands = incoming;
        } else {
            let mut merged = std::mem::take(&mut self.pending_init_commands).into_vec();
            merged.extend(incoming.into_vec());
            self.pending_init_commands = CommandBatch::from_unsorted(merged);
        }
    }
}

/// Pure integer XZ distance check against `cp.radius_m`.
fn within_checkpoint(pos: WorldVec3, cp: SandboxCheckpoint) -> bool {
    let px = pos.x.to_bits() >> 16;
    let pz = pos.z.to_bits() >> 16;
    let dx = px.saturating_sub(i64::from(cp.x_m)).unsigned_abs();
    let dz = pz.saturating_sub(i64::from(cp.z_m)).unsigned_abs();
    let r = u64::from(cp.radius_m.unsigned_abs());
    dx.saturating_mul(dx).saturating_add(dz.saturating_mul(dz)) <= r.saturating_mul(r)
}

/// Pure integer XZ Euclidean distance in millimeters between two `I48F16` positions.
fn horizontal_dist_mm(x0_bits: i64, z0_bits: i64, x1_bits: i64, z1_bits: i64) -> i32 {
    let dx = x1_bits.saturating_sub(x0_bits).unsigned_abs();
    let dz = z1_bits.saturating_sub(z0_bits).unsigned_abs();
    // Scale down by 8 bits before squaring so distances up to >2M meters never overflow u64.
    let dx_s = dx >> 8;
    let dz_s = dz >> 8;
    let dist_q8 = isqrt_u64(
        dx_s.saturating_mul(dx_s)
            .saturating_add(dz_s.saturating_mul(dz_s)),
    );
    let mm = dist_q8.saturating_mul(1_000) >> 8;
    i32::try_from(mm).unwrap_or(i32::MAX)
}
