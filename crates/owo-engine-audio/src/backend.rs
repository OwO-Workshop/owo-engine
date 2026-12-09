//! One-way fire-and-forget [`AudioBackend`] trait and concrete backends:
//!
//! - [`NullAudioBackend`]: headless deterministic sink for CI, servers, and replays.
//! - [`KiraAudioBackend`]: native `kira` backend (`MockBackend` on all native targets;
//!   `CpalBackend` on macOS or when `feature = "native-cpal"` is enabled).
//! - [`WebAudioBackend`]: `wasm32-unknown-unknown` `web-sys` WebAudio backend with
//!   explicit user-gesture unlock ([`WebAudioUnlockState`]).

use std::collections::{BTreeMap, VecDeque};
use std::fmt;

use crate::recipe::PcmBuffer;

/// Opaque identifier for a pre-loaded [`PcmBuffer`] inside an [`AudioBackend`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SoundId(pub u32);

/// Playback parameters for a fire-and-forget [`AudioCommand::Play`] event.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlayParams {
    /// Linear gain in `[0.0, 1.0]`. Non-finite values are clamped to `0.0`.
    pub gain: f32,
    /// Stereo pan in `[-1.0, 1.0]` (`-1.0` = hard left, `1.0` = hard right).
    pub pan: f32,
    /// Playback speed / pitch multiplier in `[0.25, 4.0]`.
    pub pitch: f32,
}

impl Default for PlayParams {
    fn default() -> Self {
        Self {
            gain: 1.0,
            pan: 0.0,
            pitch: 1.0,
        }
    }
}

impl PlayParams {
    /// Returns a sanitized copy with all fields finite and clamped to valid ranges.
    #[must_use]
    pub fn sanitized(self) -> Self {
        Self {
            gain: clamp_finite(self.gain, 0.0, 1.0, 0.0),
            pan: clamp_finite(self.pan, -1.0, 1.0, 0.0),
            pitch: clamp_finite(self.pitch, 0.25, 4.0, 1.0),
        }
    }
}

/// One-way fire-and-forget audio command emitted by the game/host layer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AudioCommand {
    /// Play a previously loaded sound buffer.
    Play {
        sound_id: SoundId,
        params: PlayParams,
    },
    /// Stop all currently playing voices.
    StopAll,
    /// Set master output linear gain in `[0.0, 1.0]`.
    SetMasterGain(f32),
}

/// Hard resource caps enforced across all backends and event sinks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioLimits {
    /// Maximum number of distinct [`SoundId`] buffers loaded at once.
    pub max_buffers: usize,
    /// Maximum total mono PCM samples stored across all loaded buffers.
    pub max_total_samples: usize,
    /// Maximum concurrent voices allowed before excess `Play` commands are dropped.
    pub max_active_voices: usize,
    /// Maximum pending commands buffered in [`AudioEventSink`] or pre-unlock WebAudio queues.
    pub max_queued_events: usize,
}

impl Default for AudioLimits {
    fn default() -> Self {
        Self {
            max_buffers: 128,
            max_total_samples: 4_000_000,
            max_active_voices: 32,
            max_queued_events: 256,
        }
    }
}

/// Read-only observability counters for an [`AudioBackend`].
///
/// Never fed back into `owo-engine-sim::World`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AudioStats {
    pub loaded_buffers: usize,
    pub total_samples: usize,
    pub active_voices: usize,
    pub events_accepted: u64,
    pub events_dropped: u64,
    pub unlocked: bool,
}

/// Errors returned during backend initialization or buffer loading.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AudioBackendError {
    /// Buffer count ceiling [`AudioLimits::max_buffers`] was reached.
    BufferLimitReached { max_buffers: usize },
    /// Sample budget [`AudioLimits::max_total_samples`] would be exceeded.
    SampleBudgetExceeded { requested: usize, available: usize },
    /// Buffer had invalid metadata (zero sample rate or empty sample payload).
    InvalidBuffer(&'static str),
    /// Underlying OS/WebAudio backend failed to initialize.
    BackendInit(String),
}

impl fmt::Display for AudioBackendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BufferLimitReached { max_buffers } => {
                write!(f, "audio buffer limit reached ({max_buffers})")
            }
            Self::SampleBudgetExceeded {
                requested,
                available,
            } => write!(
                f,
                "audio sample budget exceeded: requested {requested}, available {available}"
            ),
            Self::InvalidBuffer(msg) => write!(f, "invalid PCM buffer: {msg}"),
            Self::BackendInit(msg) => write!(f, "audio backend initialization failed: {msg}"),
        }
    }
}

impl std::error::Error for AudioBackendError {}

/// Thin one-way fire-and-forget audio backend contract.
///
/// Playback commands (`submit`, `flush`, `unlock`) intentionally return `()` so
/// simulation logic can never branch on audio hardware state, latency, or voice limits.
pub trait AudioBackend {
    /// Registers or replaces a compiled [`PcmBuffer`] under `id`, enforcing [`AudioLimits`].
    fn load_buffer(&mut self, id: SoundId, buffer: &PcmBuffer) -> Result<(), AudioBackendError>;

    /// Unloads a previously registered sound buffer if present.
    fn unload_buffer(&mut self, id: SoundId);

    /// Submits a fire-and-forget audio command. Excess or invalid commands are dropped safely.
    fn submit(&mut self, cmd: AudioCommand);

    /// Flushes queued commands and prunes completed voices.
    fn flush(&mut self);

    /// Unlocks audio output after a user gesture (required by browser WebAudio autoplay policy).
    fn unlock(&mut self);

    /// Returns diagnostic counters for telemetry/testing (never fed back into `World`).
    fn stats(&self) -> AudioStats;
}

fn validate_buffer(buffer: &PcmBuffer) -> Result<(), AudioBackendError> {
    if buffer.sample_rate == 0 {
        return Err(AudioBackendError::InvalidBuffer(
            "sample_rate must be non-zero",
        ));
    }
    if buffer.samples.is_empty() {
        return Err(AudioBackendError::InvalidBuffer(
            "samples must be non-empty",
        ));
    }
    Ok(())
}

fn check_buffer_budget(
    limits: AudioLimits,
    current_buffers: usize,
    current_samples: usize,
    existing_samples: Option<usize>,
    new_samples: usize,
) -> Result<usize, AudioBackendError> {
    if existing_samples.is_none() && current_buffers >= limits.max_buffers {
        return Err(AudioBackendError::BufferLimitReached {
            max_buffers: limits.max_buffers,
        });
    }
    let freed = existing_samples.unwrap_or(0);
    let base_samples = current_samples.saturating_sub(freed);
    let available = limits.max_total_samples.saturating_sub(base_samples);
    if new_samples > available {
        return Err(AudioBackendError::SampleBudgetExceeded {
            requested: new_samples,
            available,
        });
    }
    Ok(base_samples + new_samples)
}

fn clamp_finite(value: f32, min: f32, max: f32, fallback: f32) -> f32 {
    if value.is_finite() {
        value.clamp(min, max)
    } else {
        fallback
    }
}

fn sanitize_gain(gain: f32) -> f32 {
    clamp_finite(gain, 0.0, 1.0, 0.0)
}

/// Bounded one-way fire-and-forget queue decoupling sim/game events from an [`AudioBackend`].
#[derive(Debug, Clone)]
pub struct AudioEventSink {
    queue: VecDeque<AudioCommand>,
    max_queued_events: usize,
    dropped_events: u64,
}

impl AudioEventSink {
    /// Creates a new bounded fire-and-forget event sink.
    #[must_use]
    pub fn new(limits: AudioLimits) -> Self {
        Self {
            queue: VecDeque::with_capacity(limits.max_queued_events.min(1024)),
            max_queued_events: limits.max_queued_events,
            dropped_events: 0,
        }
    }

    /// Enqueues a fire-and-forget command; drops excess events when full without panicking.
    pub fn push(&mut self, cmd: AudioCommand) {
        if self.queue.len() >= self.max_queued_events {
            self.dropped_events = self.dropped_events.saturating_add(1);
            return;
        }
        self.queue.push_back(cmd);
    }

    /// Drains all queued commands into `backend` and flushes it.
    pub fn drain_into<B: AudioBackend + ?Sized>(&mut self, backend: &mut B) {
        while let Some(cmd) = self.queue.pop_front() {
            backend.submit(cmd);
        }
        backend.flush();
    }

    /// Returns the number of currently queued commands.
    #[must_use]
    pub fn len(&self) -> usize {
        self.queue.len()
    }

    /// Returns `true` if no commands are queued.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    /// Returns total commands dropped due to queue saturation.
    #[must_use]
    pub fn dropped_events(&self) -> u64 {
        self.dropped_events
    }
}

/// Headless zero-device [`AudioBackend`] for CI, replays, and headless sims.
#[derive(Debug, Clone)]
pub struct NullAudioBackend {
    limits: AudioLimits,
    buffer_samples: BTreeMap<SoundId, usize>,
    total_samples: usize,
    active_voices: usize,
    master_gain: f32,
    events_accepted: u64,
    events_dropped: u64,
}

impl Default for NullAudioBackend {
    fn default() -> Self {
        Self::new(AudioLimits::default())
    }
}

impl NullAudioBackend {
    /// Creates a new headless backend enforcing `limits`.
    #[must_use]
    pub fn new(limits: AudioLimits) -> Self {
        Self {
            limits,
            buffer_samples: BTreeMap::new(),
            total_samples: 0,
            active_voices: 0,
            master_gain: 1.0,
            events_accepted: 0,
            events_dropped: 0,
        }
    }

    /// Returns the last configured master gain (diagnostic helper).
    #[must_use]
    pub fn master_gain(&self) -> f32 {
        self.master_gain
    }
}

impl AudioBackend for NullAudioBackend {
    fn load_buffer(&mut self, id: SoundId, buffer: &PcmBuffer) -> Result<(), AudioBackendError> {
        validate_buffer(buffer)?;
        let existing = self.buffer_samples.get(&id).copied();
        let next_total = check_buffer_budget(
            self.limits,
            self.buffer_samples.len(),
            self.total_samples,
            existing,
            buffer.samples.len(),
        )?;
        self.buffer_samples.insert(id, buffer.samples.len());
        self.total_samples = next_total;
        Ok(())
    }

    fn unload_buffer(&mut self, id: SoundId) {
        if let Some(samples) = self.buffer_samples.remove(&id) {
            self.total_samples = self.total_samples.saturating_sub(samples);
        }
    }

    fn submit(&mut self, cmd: AudioCommand) {
        match cmd {
            AudioCommand::Play { sound_id, .. } => {
                if !self.buffer_samples.contains_key(&sound_id)
                    || self.active_voices >= self.limits.max_active_voices
                {
                    self.events_dropped = self.events_dropped.saturating_add(1);
                    return;
                }
                self.active_voices += 1;
                self.events_accepted = self.events_accepted.saturating_add(1);
            }
            AudioCommand::StopAll => {
                self.active_voices = 0;
                self.events_accepted = self.events_accepted.saturating_add(1);
            }
            AudioCommand::SetMasterGain(gain) => {
                self.master_gain = sanitize_gain(gain);
                self.events_accepted = self.events_accepted.saturating_add(1);
            }
        }
    }

    fn flush(&mut self) {
        // Headless voices complete immediately on flush so subsequent ticks have fresh capacity.
        self.active_voices = 0;
    }

    fn unlock(&mut self) {}

    fn stats(&self) -> AudioStats {
        AudioStats {
            loaded_buffers: self.buffer_samples.len(),
            total_samples: self.total_samples,
            active_voices: self.active_voices,
            events_accepted: self.events_accepted,
            events_dropped: self.events_dropped,
            unlocked: true,
        }
    }
}

/// Pure-Rust browser autoplay gesture-unlock state machine shared by [`WebAudioBackend`]
/// and native unit/integration tests.
#[derive(Debug, Clone)]
pub struct WebAudioUnlockState {
    unlocked: bool,
    pending: VecDeque<AudioCommand>,
    max_queued: usize,
    dropped: u64,
}

impl WebAudioUnlockState {
    /// Creates a new locked state machine with a bounded pre-unlock queue.
    #[must_use]
    pub fn new(max_queued: usize) -> Self {
        Self {
            unlocked: false,
            pending: VecDeque::with_capacity(max_queued.min(256)),
            max_queued,
            dropped: 0,
        }
    }

    /// Returns `true` once a user gesture has unlocked WebAudio.
    #[must_use]
    pub fn is_unlocked(&self) -> bool {
        self.unlocked
    }

    /// Queues a command while locked; returns `true` if the backend should execute immediately.
    pub fn on_command(&mut self, cmd: AudioCommand) -> bool {
        if self.unlocked {
            return true;
        }
        if self.pending.len() >= self.max_queued {
            self.dropped = self.dropped.saturating_add(1);
            return false;
        }
        self.pending.push_back(cmd);
        false
    }

    /// Transitions `Locked -> Unlocked` and returns all buffered commands in FIFO order.
    pub fn unlock(&mut self) -> Vec<AudioCommand> {
        self.unlocked = true;
        self.pending.drain(..).collect()
    }

    /// Returns the number of commands currently buffered awaiting gesture unlock.
    #[must_use]
    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }

    /// Returns the number of pre-unlock commands dropped due to queue saturation.
    #[must_use]
    pub fn dropped(&self) -> u64 {
        self.dropped
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod kira_backend {
    use std::collections::BTreeMap;
    use std::sync::Arc;

    use kira::backend::mock::{MockBackend, MockBackendSettings};
    use kira::sound::PlaybackState;
    use kira::sound::static_sound::{StaticSoundData, StaticSoundHandle, StaticSoundSettings};
    use kira::track::MainTrackBuilder;
    use kira::{AudioManager, AudioManagerSettings, Decibels, Frame, Panning, PlaybackRate, Tween};

    #[cfg(any(target_os = "macos", feature = "native-cpal"))]
    use kira::backend::cpal::CpalBackend;

    use super::{
        AudioBackend, AudioBackendError, AudioCommand, AudioLimits, AudioStats, SoundId,
        check_buffer_budget, sanitize_gain, validate_buffer,
    };
    use crate::recipe::PcmBuffer;

    fn linear_to_decibels(gain: f32) -> Decibels {
        let g = sanitize_gain(gain);
        if g <= 0.0001 {
            Decibels::SILENCE
        } else {
            Decibels(20.0 * g.log10())
        }
    }

    enum KiraManager {
        Mock(Box<AudioManager<MockBackend>>),
        #[cfg(any(target_os = "macos", feature = "native-cpal"))]
        Cpal(Box<AudioManager<CpalBackend>>),
    }

    impl KiraManager {
        fn play(&mut self, data: StaticSoundData) -> Result<StaticSoundHandle, String> {
            match self {
                Self::Mock(mgr) => mgr.play(data).map_err(|err| err.to_string()),
                #[cfg(any(target_os = "macos", feature = "native-cpal"))]
                Self::Cpal(mgr) => mgr.play(data).map_err(|err| err.to_string()),
            }
        }

        fn set_master_gain(&mut self, gain: f32) {
            let db = linear_to_decibels(gain);
            match self {
                Self::Mock(mgr) => mgr.main_track().set_volume(db, Tween::default()),
                #[cfg(any(target_os = "macos", feature = "native-cpal"))]
                Self::Cpal(mgr) => mgr.main_track().set_volume(db, Tween::default()),
            }
        }

        fn process_mock_block(&mut self) {
            match self {
                Self::Mock(mgr) => {
                    mgr.backend_mut().on_start_processing();
                    mgr.backend_mut().process();
                }
                #[cfg(any(target_os = "macos", feature = "native-cpal"))]
                Self::Cpal(_) => {}
            }
        }
    }

    /// Native `kira` implementation of [`AudioBackend`].
    ///
    /// Uses [`MockBackend`] on all native targets (headless-safe, zero ALSA dependency)
    /// and additionally supports [`CpalBackend`] on macOS (CoreAudio) or when
    /// `feature = "native-cpal"` is enabled.
    pub struct KiraAudioBackend {
        manager: KiraManager,
        limits: AudioLimits,
        buffers: BTreeMap<SoundId, StaticSoundData>,
        total_samples: usize,
        active_handles: Vec<StaticSoundHandle>,
        events_accepted: u64,
        events_dropped: u64,
    }

    impl KiraAudioBackend {
        /// Creates a headless deterministic `kira` backend backed by [`MockBackend`].
        pub fn new_mock(sample_rate: u32, limits: AudioLimits) -> Result<Self, AudioBackendError> {
            if sample_rate == 0 {
                return Err(AudioBackendError::BackendInit(
                    "sample_rate must be non-zero".to_string(),
                ));
            }
            let settings = AudioManagerSettings {
                main_track_builder: MainTrackBuilder::new()
                    .sound_capacity(limits.max_active_voices.max(1)),
                backend_settings: MockBackendSettings { sample_rate },
                ..AudioManagerSettings::default()
            };
            let manager = AudioManager::<MockBackend>::new(settings).map_err(|()| {
                AudioBackendError::BackendInit("kira MockBackend setup failed".to_string())
            })?;
            Ok(Self {
                manager: KiraManager::Mock(Box::new(manager)),
                limits,
                buffers: BTreeMap::new(),
                total_samples: 0,
                active_handles: Vec::with_capacity(limits.max_active_voices.min(256)),
                events_accepted: 0,
                events_dropped: 0,
            })
        }

        /// Creates a live OS audio `kira` backend backed by [`CpalBackend`].
        #[cfg(any(target_os = "macos", feature = "native-cpal"))]
        pub fn new_cpal(limits: AudioLimits) -> Result<Self, AudioBackendError> {
            let settings = AudioManagerSettings {
                main_track_builder: MainTrackBuilder::new()
                    .sound_capacity(limits.max_active_voices.max(1)),
                ..AudioManagerSettings::default()
            };
            let manager = AudioManager::<CpalBackend>::new(settings)
                .map_err(|err| AudioBackendError::BackendInit(err.to_string()))?;
            Ok(Self {
                manager: KiraManager::Cpal(Box::new(manager)),
                limits,
                buffers: BTreeMap::new(),
                total_samples: 0,
                active_handles: Vec::with_capacity(limits.max_active_voices.min(256)),
                events_accepted: 0,
                events_dropped: 0,
            })
        }

        /// Advances the internal `kira::MockBackend` mixer by one audio block (no-op on `CpalBackend`).
        pub fn process_mock_block(&mut self) {
            self.manager.process_mock_block();
            self.prune_stopped_handles();
        }

        fn prune_stopped_handles(&mut self) {
            self.active_handles
                .retain(|handle| handle.state() != PlaybackState::Stopped);
        }
    }

    impl AudioBackend for KiraAudioBackend {
        fn load_buffer(
            &mut self,
            id: SoundId,
            buffer: &PcmBuffer,
        ) -> Result<(), AudioBackendError> {
            validate_buffer(buffer)?;
            let existing = self.buffers.get(&id).map(|data| data.frames.len());
            let next_total = check_buffer_budget(
                self.limits,
                self.buffers.len(),
                self.total_samples,
                existing,
                buffer.samples.len(),
            )?;

            let frames: Arc<[Frame]> = buffer
                .to_f32_samples()
                .into_iter()
                .map(Frame::from_mono)
                .collect();
            let sound_data = StaticSoundData {
                sample_rate: buffer.sample_rate,
                frames,
                settings: StaticSoundSettings::new(),
                slice: None,
            };
            self.buffers.insert(id, sound_data);
            self.total_samples = next_total;
            Ok(())
        }

        fn unload_buffer(&mut self, id: SoundId) {
            if let Some(removed) = self.buffers.remove(&id) {
                self.total_samples = self.total_samples.saturating_sub(removed.frames.len());
            }
        }

        fn submit(&mut self, cmd: AudioCommand) {
            match cmd {
                AudioCommand::Play { sound_id, params } => {
                    self.prune_stopped_handles();
                    if self.active_handles.len() >= self.limits.max_active_voices {
                        self.events_dropped = self.events_dropped.saturating_add(1);
                        return;
                    }
                    let Some(base_data) = self.buffers.get(&sound_id) else {
                        self.events_dropped = self.events_dropped.saturating_add(1);
                        return;
                    };
                    let p = params.sanitized();
                    let data = StaticSoundData {
                        sample_rate: base_data.sample_rate,
                        frames: Arc::clone(&base_data.frames),
                        settings: StaticSoundSettings::new()
                            .volume(linear_to_decibels(p.gain))
                            .panning(Panning(p.pan))
                            .playback_rate(PlaybackRate(f64::from(p.pitch))),
                        slice: None,
                    };
                    match self.manager.play(data) {
                        Ok(handle) => {
                            self.active_handles.push(handle);
                            self.events_accepted = self.events_accepted.saturating_add(1);
                        }
                        Err(_) => {
                            self.events_dropped = self.events_dropped.saturating_add(1);
                        }
                    }
                }
                AudioCommand::StopAll => {
                    let instant = Tween {
                        duration: std::time::Duration::ZERO,
                        ..Tween::default()
                    };
                    for handle in &mut self.active_handles {
                        handle.stop(instant);
                    }
                    self.active_handles.clear();
                    self.events_accepted = self.events_accepted.saturating_add(1);
                }
                AudioCommand::SetMasterGain(gain) => {
                    self.manager.set_master_gain(gain);
                    self.events_accepted = self.events_accepted.saturating_add(1);
                }
            }
        }

        fn flush(&mut self) {
            self.prune_stopped_handles();
        }

        fn unlock(&mut self) {}

        fn stats(&self) -> AudioStats {
            AudioStats {
                loaded_buffers: self.buffers.len(),
                total_samples: self.total_samples,
                active_voices: self.active_handles.len(),
                events_accepted: self.events_accepted,
                events_dropped: self.events_dropped,
                unlocked: true,
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub use kira_backend::KiraAudioBackend;

#[cfg(target_arch = "wasm32")]
mod web_backend {
    use std::collections::BTreeMap;

    use web_sys::{
        AudioBufferSourceNode, AudioContext, AudioContextState, AudioScheduledSourceNode, GainNode,
    };

    use super::{
        AudioBackend, AudioBackendError, AudioCommand, AudioLimits, AudioStats, SoundId,
        WebAudioUnlockState, check_buffer_budget, sanitize_gain, validate_buffer,
    };
    use crate::recipe::PcmBuffer;

    /// Browser `web-sys` WebAudio implementation of [`AudioBackend`] with gesture unlock.
    pub struct WebAudioBackend {
        context: Option<AudioContext>,
        master_gain_node: Option<GainNode>,
        unlock_state: WebAudioUnlockState,
        limits: AudioLimits,
        buffers: BTreeMap<SoundId, PcmBuffer>,
        total_samples: usize,
        active_sources: Vec<AudioBufferSourceNode>,
        master_gain: f32,
        events_accepted: u64,
        events_dropped: u64,
    }

    impl Default for WebAudioBackend {
        fn default() -> Self {
            Self::new(AudioLimits::default())
        }
    }

    impl WebAudioBackend {
        /// Creates a locked WebAudio backend; call [`AudioBackend::unlock`] inside a user gesture.
        #[must_use]
        pub fn new(limits: AudioLimits) -> Self {
            Self {
                context: None,
                master_gain_node: None,
                unlock_state: WebAudioUnlockState::new(limits.max_queued_events),
                limits,
                buffers: BTreeMap::new(),
                total_samples: 0,
                active_sources: Vec::with_capacity(limits.max_active_voices.min(256)),
                master_gain: 1.0,
                events_accepted: 0,
                events_dropped: 0,
            }
        }

        fn ensure_context(&mut self) -> Option<(&AudioContext, &GainNode)> {
            if self.context.is_none() {
                let ctx = AudioContext::new().ok()?;
                let gain = ctx.create_gain().ok()?;
                gain.gain().set_value(self.master_gain);
                gain.connect_with_audio_node(&ctx.destination()).ok()?;
                self.context = Some(ctx);
                self.master_gain_node = Some(gain);
            }
            match (&self.context, &self.master_gain_node) {
                (Some(ctx), Some(gain)) => Some((ctx, gain)),
                _ => None,
            }
        }

        fn execute_command(&mut self, cmd: AudioCommand) {
            match cmd {
                AudioCommand::Play { sound_id, params } => {
                    if self.active_sources.len() >= self.limits.max_active_voices {
                        self.events_dropped = self.events_dropped.saturating_add(1);
                        return;
                    }
                    let Some(pcm) = self.buffers.get(&sound_id).cloned() else {
                        self.events_dropped = self.events_dropped.saturating_add(1);
                        return;
                    };
                    let Some((ctx, master)) = self.ensure_context() else {
                        self.events_dropped = self.events_dropped.saturating_add(1);
                        return;
                    };
                    let Ok(audio_buf) =
                        ctx.create_buffer(1, pcm.samples.len() as u32, pcm.sample_rate as f32)
                    else {
                        self.events_dropped = self.events_dropped.saturating_add(1);
                        return;
                    };
                    let samples_f32 = pcm.to_f32_samples();
                    if audio_buf.copy_to_channel(&samples_f32, 0).is_err() {
                        self.events_dropped = self.events_dropped.saturating_add(1);
                        return;
                    }
                    let Ok(source) = ctx.create_buffer_source() else {
                        self.events_dropped = self.events_dropped.saturating_add(1);
                        return;
                    };
                    let Ok(gain_node) = ctx.create_gain() else {
                        self.events_dropped = self.events_dropped.saturating_add(1);
                        return;
                    };
                    let Ok(panner) = ctx.create_stereo_panner() else {
                        self.events_dropped = self.events_dropped.saturating_add(1);
                        return;
                    };
                    let p = params.sanitized();
                    source.set_buffer(Some(&audio_buf));
                    source.playback_rate().set_value(p.pitch);
                    gain_node.gain().set_value(p.gain);
                    panner.pan().set_value(p.pan);
                    if source.connect_with_audio_node(&gain_node).is_err()
                        || gain_node.connect_with_audio_node(&panner).is_err()
                        || panner.connect_with_audio_node(master).is_err()
                        || source.start().is_err()
                    {
                        self.events_dropped = self.events_dropped.saturating_add(1);
                        return;
                    }
                    self.active_sources.push(source);
                    self.events_accepted = self.events_accepted.saturating_add(1);
                }
                AudioCommand::StopAll => {
                    // Keep the unlocked AudioContext alive; stop retained source nodes directly.
                    for source in self.active_sources.drain(..) {
                        let _ = AudioScheduledSourceNode::stop(&source);
                        let _ = source.disconnect();
                    }
                    self.events_accepted = self.events_accepted.saturating_add(1);
                }
                AudioCommand::SetMasterGain(gain) => {
                    self.master_gain = sanitize_gain(gain);
                    if let Some(node) = &self.master_gain_node {
                        node.gain().set_value(self.master_gain);
                    }
                    self.events_accepted = self.events_accepted.saturating_add(1);
                }
            }
        }
    }

    impl AudioBackend for WebAudioBackend {
        fn load_buffer(
            &mut self,
            id: SoundId,
            buffer: &PcmBuffer,
        ) -> Result<(), AudioBackendError> {
            validate_buffer(buffer)?;
            let existing = self.buffers.get(&id).map(|b| b.samples.len());
            let next_total = check_buffer_budget(
                self.limits,
                self.buffers.len(),
                self.total_samples,
                existing,
                buffer.samples.len(),
            )?;
            self.buffers.insert(id, buffer.clone());
            self.total_samples = next_total;
            Ok(())
        }

        fn unload_buffer(&mut self, id: SoundId) {
            if let Some(removed) = self.buffers.remove(&id) {
                self.total_samples = self.total_samples.saturating_sub(removed.samples.len());
            }
        }

        fn submit(&mut self, cmd: AudioCommand) {
            if self.unlock_state.on_command(cmd) {
                self.execute_command(cmd);
            }
        }

        fn flush(&mut self) {
            // One-shot AudioBufferSourceNodes self-reclaim; reset burst source list per flush.
            self.active_sources.clear();
        }

        fn unlock(&mut self) {
            if let Some((ctx, _)) = self.ensure_context()
                && ctx.state() == AudioContextState::Suspended
            {
                let _ = ctx.resume();
            }
            let queued = self.unlock_state.unlock();
            for cmd in queued {
                self.execute_command(cmd);
            }
        }

        fn stats(&self) -> AudioStats {
            AudioStats {
                loaded_buffers: self.buffers.len(),
                total_samples: self.total_samples,
                active_voices: self.active_sources.len(),
                events_accepted: self.events_accepted,
                events_dropped: self.events_dropped + self.unlock_state.dropped(),
                unlocked: self.unlock_state.is_unlocked(),
            }
        }
    }
}

#[cfg(target_arch = "wasm32")]
pub use web_backend::WebAudioBackend;
