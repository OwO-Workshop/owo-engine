//! 4-Tier verification suite for `RNDR-06` (`RULE-030`):
//!
//! - Tier 1 (Unit): Procedural `sfxr` & `FunDSP` JSON recipe compiler produces
//!   bit-exact deterministic PCM `blake3` hashes and rejects malformed recipes
//!   with typed `RecipeError`s.
//! - Tier 2 (Integration): One-way fire-and-forget `AudioBackend` trait works
//!   with `NullAudioBackend`, `KiraAudioBackend` (`MockBackend` + macOS `CpalBackend`),
//!   and `WebAudioUnlockState` (browser gesture unlock).
//! - Tier 3 (Sim): 10,000-tick headless `owo-engine-sim` (`CoreParityWorld`) run
//!   with `NullAudioBackend` matches active `KiraAudioBackend` `chain_hash` bit-for-bit.
//! - Tier 4 (Agent Fuzzing): Malformed JSON recipes and 50,000-event fire-and-forget
//!   burst floods maintain bounded voice/buffer usage with zero panics.

use owo_engine_audio::{
    AudioBackend, AudioBackendError, AudioCommand, AudioEventSink, AudioLimits, NullAudioBackend,
    PlayParams, RecipeError, RecipeLimits, SoundId, WebAudioUnlockState, compile_recipe_json,
    compile_recipe_json_with_limits,
};

#[cfg(not(target_arch = "wasm32"))]
use owo_engine_audio::KiraAudioBackend;

const LASER_SFXR_JSON: &str = r#"{
  "kind": "sfxr",
  "waveform": "square",
  "sample_rate": 44100,
  "seed": 42,
  "base_freq_hz": 880.0,
  "min_freq_hz": 120.0,
  "freq_slide_hz_per_sec": -1800.0,
  "attack_ms": 5,
  "sustain_ms": 60,
  "sustain_punch": 0.35,
  "decay_ms": 140,
  "duty": 0.4,
  "duty_sweep_per_sec": 0.5,
  "vibrato_depth_hz": 15.0,
  "vibrato_speed_hz": 18.0,
  "arp_mod_ratio": 1.25,
  "arp_speed_ms": 40,
  "lpf_cutoff_hz": 6000.0,
  "hpf_cutoff_hz": 80.0,
  "gain": 0.75
}"#;

const FUNDSP_BELL_JSON: &str = r#"{
  "kind": "fundsp",
  "sample_rate": 44100,
  "duration_ms": 220,
  "seed": 7,
  "gain": 0.8,
  "output": 6,
  "nodes": [
    { "op": "sine", "freq_hz": 523.25 },
    { "op": "triangle", "freq_hz": 1046.5 },
    { "op": "gain", "input": 1, "amount": 0.35 },
    { "op": "add", "a": 0, "b": 2 },
    { "op": "adsr", "attack_ms": 5, "decay_ms": 80, "sustain_level": 0.4, "release_ms": 100 },
    { "op": "mul", "a": 3, "b": 4 },
    { "op": "lowpass", "input": 5, "cutoff_hz": 4500.0 }
  ]
}"#;

// ============================================================================
// Tier 1: Unit (< 1 s) — deterministic sfxr / FunDSP compilation & typed errors
// ============================================================================

#[test]
fn tier1_sfxr_and_fundsp_compile_deterministically() {
    let pcm_a = compile_recipe_json(LASER_SFXR_JSON).expect("valid sfxr recipe");
    let pcm_b = compile_recipe_json(LASER_SFXR_JSON).expect("repeat sfxr recipe");
    assert_eq!(pcm_a.sample_rate, 44_100);
    assert_eq!(pcm_a.duration_ms(), 205);
    assert_eq!(pcm_a.samples, pcm_b.samples);
    assert_eq!(pcm_a.blake3_hash(), pcm_b.blake3_hash());
    assert!(
        pcm_a.samples.iter().any(|&s| s != 0),
        "sfxr recipe must synthesize non-silent audio"
    );

    let bell_a = compile_recipe_json(FUNDSP_BELL_JSON).expect("valid fundsp recipe");
    let bell_b = compile_recipe_json(FUNDSP_BELL_JSON).expect("repeat fundsp recipe");
    assert_eq!(bell_a.sample_rate, 44_100);
    assert_eq!(bell_a.duration_ms(), 220);
    assert_eq!(bell_a.samples, bell_b.samples);
    assert_eq!(bell_a.blake3_hash(), bell_b.blake3_hash());
    assert_ne!(
        pcm_a.blake3_hash(),
        bell_a.blake3_hash(),
        "distinct recipes must produce distinct blake3 hashes"
    );
    assert!(
        bell_a.samples.iter().any(|&s| s != 0),
        "fundsp recipe must synthesize non-silent audio"
    );
}

#[test]
fn tier1_all_waveforms_and_fundsp_ops_compile_deterministically() {
    for waveform in ["square", "sawtooth", "sine", "triangle", "noise"] {
        let json = format!(
            r#"{{"kind":"sfxr","waveform":"{waveform}","base_freq_hz":330.0,"sustain_ms":25,"decay_ms":25,"seed":99}}"#
        );
        let a = compile_recipe_json(&json).expect("waveform recipe should compile");
        let b = compile_recipe_json(&json).expect("repeat waveform recipe should compile");
        assert_eq!(a.blake3_hash(), b.blake3_hash());
        assert!(!a.samples.is_empty());
    }

    let ops_json = r#"{
      "kind": "fundsp",
      "sample_rate": 22050,
      "duration_ms": 60,
      "seed": 11,
      "output": 7,
      "nodes": [
        { "op": "saw", "freq_hz": 220.0 },
        { "op": "square", "freq_hz": 440.0, "duty": 0.3 },
        { "op": "noise", "seed": 5 },
        { "op": "constant", "value": 0.15 },
        { "op": "mul", "a": 2, "b": 3 },
        { "op": "add", "a": 0, "b": 4 },
        { "op": "highpass", "input": 5, "cutoff_hz": 120.0 },
        { "op": "clamp", "input": 6, "min": -0.9, "max": 0.9 }
      ]
    }"#;
    let a = compile_recipe_json(ops_json).expect("full ops fundsp graph");
    let b = compile_recipe_json(ops_json).expect("repeat full ops fundsp graph");
    assert_eq!(a.blake3_hash(), b.blake3_hash());
    assert!(a.samples.iter().any(|&s| s != 0));
}

#[test]
fn tier1_malformed_recipes_return_typed_errors() {
    // Payload too large
    let small_limits = RecipeLimits {
        max_json_bytes: 32,
        ..RecipeLimits::default()
    };
    assert!(matches!(
        compile_recipe_json_with_limits(LASER_SFXR_JSON, small_limits),
        Err(RecipeError::PayloadTooLarge { .. })
    ));

    // Interior NUL byte
    assert_eq!(
        compile_recipe_json("{\"kind\":\"sfxr\"\0}"),
        Err(RecipeError::ContainsNulByte)
    );

    // Invalid JSON / unknown field
    assert!(matches!(
        compile_recipe_json("{not json"),
        Err(RecipeError::InvalidJson(_))
    ));
    assert!(matches!(
        compile_recipe_json(
            r#"{"kind":"sfxr","waveform":"sine","base_freq_hz":440.0,"mystery":1}"#
        ),
        Err(RecipeError::InvalidJson(_))
    ));

    // Invalid sample rate
    assert_eq!(
        compile_recipe_json(
            r#"{"kind":"sfxr","waveform":"sine","base_freq_hz":440.0,"sample_rate":4000}"#
        ),
        Err(RecipeError::InvalidSampleRate(4000))
    );

    // Zero duration
    assert_eq!(
        compile_recipe_json(
            r#"{"kind":"sfxr","waveform":"sine","base_freq_hz":440.0,"attack_ms":0,"sustain_ms":0,"decay_ms":0}"#
        ),
        Err(RecipeError::ZeroDuration)
    );

    // Duration too long
    assert!(matches!(
        compile_recipe_json(
            r#"{"kind":"sfxr","waveform":"sine","base_freq_hz":440.0,"sustain_ms":20000}"#
        ),
        Err(RecipeError::DurationTooLong { .. })
    ));

    // Out-of-range frequency
    assert!(matches!(
        compile_recipe_json(r#"{"kind":"sfxr","waveform":"sine","base_freq_hz":99999.0}"#),
        Err(RecipeError::InvalidParameter {
            field: "base_freq_hz",
            ..
        })
    ));

    // Empty FunDSP graph
    assert_eq!(
        compile_recipe_json(r#"{"kind":"fundsp","duration_ms":100,"output":0,"nodes":[]}"#),
        Err(RecipeError::EmptyGraph)
    );

    // Out-of-bounds node ref
    assert!(matches!(
        compile_recipe_json(
            r#"{"kind":"fundsp","duration_ms":100,"output":0,"nodes":[{"op":"gain","input":9,"amount":0.5}]}"#
        ),
        Err(RecipeError::InvalidNodeRef {
            node: 0,
            target: 9,
            node_count: 1
        })
    ));

    // Direct and indirect cycles in FunDSP graph
    assert!(matches!(
        compile_recipe_json(
            r#"{"kind":"fundsp","duration_ms":100,"output":0,"nodes":[{"op":"gain","input":0,"amount":0.5}]}"#
        ),
        Err(RecipeError::CycleDetected { node: 0 })
    ));
    assert!(matches!(
        compile_recipe_json(
            r#"{"kind":"fundsp","duration_ms":100,"output":0,"nodes":[{"op":"gain","input":1,"amount":0.5},{"op":"gain","input":0,"amount":0.5}]}"#
        ),
        Err(RecipeError::CycleDetected { .. })
    ));

    // Invalid Clamp min > max
    assert!(matches!(
        compile_recipe_json(
            r#"{"kind":"fundsp","duration_ms":50,"output":1,"nodes":[{"op":"sine","freq_hz":440.0},{"op":"clamp","input":0,"min":0.5,"max":-0.5}]}"#
        ),
        Err(RecipeError::InvalidParameter { field: "min", .. })
    ));
}

#[test]
fn tier1_huge_arp_and_adsr_ms_do_not_truncate_across_targets() {
    // Regression for 32-bit wasm32 usize truncation when sample_rate * ms / 1000 > u32::MAX.
    let sfxr_no_arp = compile_recipe_json(
        r#"{"kind":"sfxr","waveform":"square","sample_rate":96000,"base_freq_hz":440.0,"sustain_ms":20,"decay_ms":20,"arp_mod_ratio":2.0,"arp_speed_ms":0}"#,
    )
    .expect("no arp");
    let sfxr_huge_arp = compile_recipe_json(
        r#"{"kind":"sfxr","waveform":"square","sample_rate":96000,"base_freq_hz":440.0,"sustain_ms":20,"decay_ms":20,"arp_mod_ratio":2.0,"arp_speed_ms":4294967295}"#,
    )
    .expect("huge arp");
    assert_eq!(
        sfxr_no_arp.blake3_hash(),
        sfxr_huge_arp.blake3_hash(),
        "arp_speed_ms = u32::MAX must never wrap and trigger mid-clip"
    );

    let fundsp_huge_adsr = compile_recipe_json(
        r#"{"kind":"fundsp","sample_rate":96000,"duration_ms":20,"output":2,"nodes":[{"op":"sine","freq_hz":440.0},{"op":"adsr","attack_ms":4294967295,"decay_ms":0,"sustain_level":1.0,"release_ms":0},{"op":"mul","a":0,"b":1}]}"#,
    )
    .expect("huge adsr");
    assert!(!fundsp_huge_adsr.samples.is_empty());
}

// ============================================================================
// Tier 2: Integration (1-5 s) — Null, Kira, and WebAudio gesture unlock
// ============================================================================

#[test]
fn tier2_null_backend_and_sink_enforce_budgets() {
    let buf = compile_recipe_json(LASER_SFXR_JSON).expect("valid laser");
    let limits = AudioLimits {
        max_buffers: 2,
        max_total_samples: buf.samples.len() * 2,
        max_active_voices: 4,
        max_queued_events: 8,
    };

    let mut backend = NullAudioBackend::new(limits);
    backend.load_buffer(SoundId(1), &buf).expect("load sound 1");
    backend.load_buffer(SoundId(2), &buf).expect("load sound 2");
    assert_eq!(
        backend.load_buffer(SoundId(3), &buf),
        Err(AudioBackendError::BufferLimitReached { max_buffers: 2 })
    );

    // Replacing existing sound ID stays within budget.
    backend
        .load_buffer(SoundId(2), &buf)
        .expect("replace sound 2");

    let mut sink = AudioEventSink::new(limits);
    for _ in 0..10 {
        sink.push(AudioCommand::Play {
            sound_id: SoundId(1),
            params: PlayParams::default(),
        });
    }
    assert_eq!(sink.len(), 8);
    assert_eq!(sink.dropped_events(), 2);

    sink.drain_into(&mut backend);
    assert!(sink.is_empty());
    let stats = backend.stats();
    assert_eq!(stats.loaded_buffers, 2);
    assert_eq!(stats.events_accepted, 4);
    assert_eq!(stats.events_dropped, 4);

    // Sanitization of non-finite master gain.
    backend.submit(AudioCommand::SetMasterGain(f32::NAN));
    assert_eq!(backend.master_gain(), 0.0);
    backend.submit(AudioCommand::SetMasterGain(2.5));
    assert_eq!(backend.master_gain(), 1.0);

    backend.unload_buffer(SoundId(1));
    assert_eq!(backend.stats().loaded_buffers, 1);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn tier2_kira_mock_backend_plays_compiled_recipes_and_caps_voices() {
    let laser = compile_recipe_json(LASER_SFXR_JSON).expect("laser");
    let bell = compile_recipe_json(FUNDSP_BELL_JSON).expect("bell");
    let limits = AudioLimits {
        max_buffers: 8,
        max_total_samples: 200_000,
        max_active_voices: 3,
        max_queued_events: 16,
    };

    let mut kira = KiraAudioBackend::new_mock(44_100, limits).expect("kira mock init");
    kira.load_buffer(SoundId(1), &laser).expect("load laser");
    kira.load_buffer(SoundId(2), &bell).expect("load bell");

    // Submit 5 plays against a 3-voice cap (including NaN params sanitized safely).
    for i in 0..5 {
        let params = if i == 0 {
            PlayParams {
                gain: f32::NAN,
                pan: f32::INFINITY,
                pitch: f32::NEG_INFINITY,
            }
        } else {
            PlayParams {
                gain: 0.7,
                pan: -0.25,
                pitch: 1.0,
            }
        };
        kira.submit(AudioCommand::Play {
            sound_id: SoundId(if i % 2 == 0 { 1 } else { 2 }),
            params,
        });
    }
    let stats = kira.stats();
    assert_eq!(stats.loaded_buffers, 2);
    assert!(stats.active_voices <= 3);
    assert_eq!(stats.events_accepted, 3);
    assert_eq!(stats.events_dropped, 2);

    kira.process_mock_block();
    kira.submit(AudioCommand::SetMasterGain(0.5));
    kira.submit(AudioCommand::StopAll);
    kira.process_mock_block();
    assert_eq!(kira.stats().active_voices, 0);
}

#[test]
fn tier2_webaudio_gesture_unlock_state_machine() {
    let mut unlock = WebAudioUnlockState::new(3);
    assert!(!unlock.is_unlocked());

    // Commands submitted before user gesture are queued up to max_queued.
    for id in 1..=5 {
        let immediate = unlock.on_command(AudioCommand::Play {
            sound_id: SoundId(id),
            params: PlayParams::default(),
        });
        assert!(!immediate);
    }
    assert_eq!(unlock.pending_len(), 3);
    assert_eq!(unlock.dropped(), 2);

    // User gesture unlocks and returns queued commands in FIFO order.
    let drained = unlock.unlock();
    assert!(unlock.is_unlocked());
    assert_eq!(unlock.pending_len(), 0);
    assert_eq!(drained.len(), 3);
    assert_eq!(
        drained[0],
        AudioCommand::Play {
            sound_id: SoundId(1),
            params: PlayParams::default()
        }
    );
    assert_eq!(
        drained[2],
        AudioCommand::Play {
            sound_id: SoundId(3),
            params: PlayParams::default()
        }
    );

    // Post-unlock commands execute immediately.
    assert!(unlock.on_command(AudioCommand::StopAll));
}

// ============================================================================
// Tier 3: Sim (2-10 s) — 10k-tick headless Null vs active Kira chain_hash parity
// ============================================================================

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn tier3_sim_10k_ticks_null_matches_active_kira_bit_for_bit() {
    use owo_engine_sim::{
        CORE_PARITY_MAP_HASH, CORE_PARITY_SEED, CoreParityInput, CoreParityWorld, SimDriver,
    };

    const TICKS: u64 = 10_000;

    let laser = compile_recipe_json(LASER_SFXR_JSON).expect("laser");
    let bell = compile_recipe_json(FUNDSP_BELL_JSON).expect("bell");
    let limits = AudioLimits {
        max_buffers: 8,
        max_total_samples: 200_000,
        max_active_voices: 8,
        max_queued_events: 32,
    };

    let mut null_backend = NullAudioBackend::new(limits);
    null_backend.load_buffer(SoundId(1), &laser).expect("load");
    null_backend.load_buffer(SoundId(2), &bell).expect("load");

    let mut kira_backend = KiraAudioBackend::new_mock(44_100, limits).expect("kira mock");
    kira_backend.load_buffer(SoundId(1), &laser).expect("load");
    kira_backend.load_buffer(SoundId(2), &bell).expect("load");

    let mut sim_null = SimDriver::new(
        CoreParityWorld::new(CORE_PARITY_SEED, CORE_PARITY_MAP_HASH),
        CoreParityInput::default(),
    )
    .expect("sim_null init");
    let mut sim_kira = SimDriver::new(
        CoreParityWorld::new(CORE_PARITY_SEED, CORE_PARITY_MAP_HASH),
        CoreParityInput::default(),
    )
    .expect("sim_kira init");

    let mut sink_null = AudioEventSink::new(limits);
    let mut sink_kira = AudioEventSink::new(limits);

    for tick in 0..TICKS {
        let input = CoreParityInput {
            buttons: ((tick % 7) == 0) as u32 | ((((tick % 13) == 0) as u32) << 1),
            move_x: ((tick % 200) as i16).wrapping_sub(100),
            move_y: ((tick % 160) as i16).wrapping_sub(80),
        };
        sim_null.set_input(input);
        sim_kira.set_input(input);

        let r_null = sim_null.tick();
        let r_kira = sim_kira.tick();

        // Fire-and-forget audio commands derived strictly one-way from tick/input.
        if input.buttons & 1 != 0 {
            let cmd = AudioCommand::Play {
                sound_id: SoundId(1),
                params: PlayParams::default(),
            };
            sink_null.push(cmd);
            sink_kira.push(cmd);
        }
        if input.buttons & 2 != 0 {
            let cmd = AudioCommand::Play {
                sound_id: SoundId(2),
                params: PlayParams {
                    gain: 0.6,
                    pan: 0.2,
                    pitch: 1.1,
                },
            };
            sink_null.push(cmd);
            sink_kira.push(cmd);
        }
        if tick % 250 == 0 {
            sink_null.push(AudioCommand::StopAll);
            sink_kira.push(AudioCommand::StopAll);
        }

        sink_null.drain_into(&mut null_backend);
        sink_kira.drain_into(&mut kira_backend);
        if tick % 64 == 0 {
            kira_backend.process_mock_block();
        }

        if tick % 1_000 == 999 {
            assert_eq!(
                r_null.chain_hash, r_kira.chain_hash,
                "chain_hash diverged at tick {tick}"
            );
        }
    }

    assert_eq!(sim_null.tick_count(), TICKS);
    assert_eq!(sim_kira.tick_count(), TICKS);
    assert_eq!(
        sim_null.chain_hash(),
        sim_kira.chain_hash(),
        "10k-tick chain_hash must be bit-identical between NullAudioBackend and active KiraAudioBackend"
    );
    assert!(kira_backend.stats().events_accepted > 0);
}

// ============================================================================
// Tier 4: Agent Fuzzing — malformed JSON recipes & burst event floods
// ============================================================================

#[test]
fn tier4_fuzz_malformed_audio_json_recipes_zero_panics() {
    let mut state: u64 = 0x5eed_cafe_1234_5678;
    let mut next_u64 = || {
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        state.wrapping_mul(0x2545_f491_4f6c_dd1d)
    };

    // 1. Adversarial static corpus
    let static_cases = [
        "",
        "null",
        "[]",
        "{}",
        r#"{"kind":"unknown"}"#,
        r#"{"kind":"sfxr","waveform":"sine","base_freq_hz":-1.0}"#,
        r#"{"kind":"sfxr","waveform":"sine","base_freq_hz":1e308}"#,
        r#"{"kind":"sfxr","waveform":"sine","base_freq_hz":440.0,"duty":0.0}"#,
        r#"{"kind":"sfxr","waveform":"sine","base_freq_hz":440.0,"gain":1.5}"#,
        r#"{"kind":"sfxr","waveform":"sine","base_freq_hz":440.0,"lpf_cutoff_hz":5.0}"#,
        r#"{"kind":"sfxr","waveform":"sine","base_freq_hz":440.0,"hpf_cutoff_hz":99999.0}"#,
        r#"{"kind":"fundsp","duration_ms":100,"output":0,"nodes":[{"op":"add","a":0,"b":0}]}"#,
        r#"{"kind":"fundsp","duration_ms":100,"output":2,"nodes":[{"op":"sine","freq_hz":440.0}]}"#,
        r#"{"kind":"fundsp","duration_ms":0,"output":0,"nodes":[{"op":"sine","freq_hz":440.0}]}"#,
    ];
    for case in static_cases {
        assert!(
            compile_recipe_json(case).is_err(),
            "malformed recipe must fail closed: {case}"
        );
    }

    // 2. Oversized payload
    let huge = format!("{{\"kind\":\"sfxr\",\"pad\":\"{}\"}}", "a".repeat(70_000));
    assert!(matches!(
        compile_recipe_json(&huge),
        Err(RecipeError::PayloadTooLarge { .. })
    ));

    // 3. 300 deterministic randomized corrupt/cyclic/truncated inputs
    let base_bytes = FUNDSP_BELL_JSON.as_bytes();
    for i in 0..300 {
        let mode = i % 4;
        let payload = match mode {
            0 => {
                // Random prefix truncation
                let cut = (next_u64() as usize) % (base_bytes.len().saturating_sub(1).max(1));
                String::from_utf8_lossy(&base_bytes[..cut]).into_owned()
            }
            1 => {
                // Random cyclic FunDSP graph of size 2..16
                let n = 2 + ((next_u64() as usize) % 14);
                let mut nodes = Vec::with_capacity(n);
                for idx in 0..n {
                    let target = (idx + 1) % n;
                    nodes.push(format!(r#"{{"op":"gain","input":{target},"amount":0.5}}"#));
                }
                format!(
                    r#"{{"kind":"fundsp","duration_ms":50,"output":0,"nodes":[{}]}}"#,
                    nodes.join(",")
                )
            }
            2 => {
                // Excessive node count (> 64)
                let n = 65 + ((next_u64() as usize) % 20);
                let nodes = vec![r#"{"op":"constant","value":0.0}"#; n].join(",");
                format!(r#"{{"kind":"fundsp","duration_ms":50,"output":0,"nodes":[{nodes}]}}"#)
            }
            _ => {
                // Random ASCII garbage with embedded quotes/braces/NULs
                let len = 1 + ((next_u64() as usize) % 128);
                let mut s = String::with_capacity(len);
                for _ in 0..len {
                    let b = (next_u64() % 96) as u8;
                    let ch = if b == 0 { '\0' } else { (b + 31) as char };
                    s.push(ch);
                }
                s
            }
        };
        assert!(
            compile_recipe_json(&payload).is_err(),
            "fuzzed malformed recipe #{i} (mode {mode}) must return Err"
        );
    }
}

#[test]
fn tier4_fuzz_burst_event_flood_stays_strictly_bounded() {
    let laser = compile_recipe_json(LASER_SFXR_JSON).expect("laser");
    let limits = AudioLimits {
        max_buffers: 4,
        max_total_samples: laser.samples.len() * 4,
        max_active_voices: 16,
        max_queued_events: 128,
    };

    const FLOOD_EVENTS: u64 = 50_000;

    // 1. Flood NullAudioBackend via AudioEventSink
    let mut null_backend = NullAudioBackend::new(limits);
    null_backend.load_buffer(SoundId(1), &laser).expect("load");
    let mut sink = AudioEventSink::new(limits);
    for i in 0..FLOOD_EVENTS {
        sink.push(AudioCommand::Play {
            sound_id: SoundId(if i % 10 == 0 { 999 } else { 1 }),
            params: PlayParams {
                gain: if i % 17 == 0 { f32::NAN } else { 0.8 },
                pan: ((i % 200) as f32 / 100.0) - 1.0,
                pitch: 0.5 + (i % 10) as f32 * 0.2,
            },
        });
        assert!(sink.len() <= limits.max_queued_events);
    }
    let sink_dropped = sink.dropped_events();
    sink.drain_into(&mut null_backend);
    let stats = null_backend.stats();
    assert!(stats.active_voices <= limits.max_active_voices);
    assert!(stats.loaded_buffers <= limits.max_buffers);
    assert!(stats.total_samples <= limits.max_total_samples);
    assert_eq!(
        stats.events_accepted + stats.events_dropped + sink_dropped,
        FLOOD_EVENTS
    );

    // 2. Direct 50,000-event burst into KiraAudioBackend::new_mock
    #[cfg(not(target_arch = "wasm32"))]
    {
        let mut kira = KiraAudioBackend::new_mock(44_100, limits).expect("kira mock");
        kira.load_buffer(SoundId(1), &laser).expect("load");
        for i in 0..FLOOD_EVENTS {
            kira.submit(AudioCommand::Play {
                sound_id: SoundId(if i % 5 == 0 { 42 } else { 1 }),
                params: PlayParams {
                    gain: 0.5,
                    pan: 0.0,
                    pitch: 1.0,
                },
            });
            if i % 1_000 == 0 {
                assert!(kira.stats().active_voices <= limits.max_active_voices);
            }
        }
        let kstats = kira.stats();
        assert!(kstats.active_voices <= limits.max_active_voices);
        assert!(kstats.loaded_buffers <= limits.max_buffers);
        assert!(kstats.total_samples <= limits.max_total_samples);
        assert_eq!(kstats.events_accepted + kstats.events_dropped, FLOOD_EVENTS);
    }
}
