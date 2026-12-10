//! Tier 3 (Sim, 2-10 s): Loading a `#tape=` URL deep-link in `WebShell` reproduces
//! the exact `chain_hash` verified by `owo-engine-sim` / `wasmtime` (`RNDR-07`, `RULE-030`).

use std::path::PathBuf;

use owo_engine_sim::{
    CORE_PARITY_DEFAULT_TICKS, CORE_PARITY_MAP_HASH, CORE_PARITY_SEED, CORE_PARITY_TICK_RATE_HZ,
    Tape, encode_tape_fragment, hex_encode_32, record_core_parity_tape, record_reference_tape,
    verify_core_parity_tape, verify_reference_tape,
};
use owo_engine_web::{
    HUD_FLAG_DEEP_LINK_ERROR, HUD_FLAG_REPLAY_ACTIVE, ShellReplayState, WasmBackendKind, WebShell,
    verify_core_parity_tape_deep_link, verify_reference_tape_deep_link,
};

#[test]
fn golden_core_parity_tape_deep_link_reproduces_exact_chain_hash() {
    let golden_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("tests")
        .join("golden")
        .join("core-parity-v1.tape");
    let bytes = std::fs::read(&golden_path).expect("read golden core-parity-v1.tape");
    let golden_tape = Tape::decode(&bytes).expect("decode golden tape");
    let native_report = verify_core_parity_tape(&golden_tape).expect("native verify golden tape");

    let fragment = encode_tape_fragment(&golden_tape).expect("encode #tape= fragment");
    let url = format!("https://example.invalid/owo/{fragment}");

    // Direct helper parity.
    let direct_report =
        verify_core_parity_tape_deep_link(&url).expect("verify core-parity deep-link");
    assert_eq!(
        direct_report.final_chain_hash,
        native_report.final_chain_hash
    );
    assert_eq!(
        direct_report.final_state_hash,
        native_report.final_state_hash
    );
    assert_eq!(direct_report.ticks_verified, native_report.ticks_verified);

    // WebShell boot + verify publishes exact chain_hash into the Int32Array HUD bridge.
    let mut shell = WebShell::boot(WasmBackendKind::WebGpu, &url);
    assert!(shell.hud().has_flag(HUD_FLAG_REPLAY_ACTIVE));
    assert!(!shell.hud().has_flag(HUD_FLAG_DEEP_LINK_ERROR));
    // Unverified chain_hash must remain zero until deterministic verification succeeds.
    assert_eq!(shell.hud().chain_hash(), [0_u8; 32]);

    let shell_report = shell
        .verify_loaded_core_parity_replay()
        .expect("shell verify core-parity replay");
    assert_eq!(
        shell_report.final_chain_hash,
        native_report.final_chain_hash
    );
    assert_eq!(shell.hud().chain_hash(), native_report.final_chain_hash);
    assert_eq!(
        shell.hud_chain_hash_hex(),
        hex_encode_32(&native_report.final_chain_hash)
    );
    assert_eq!(shell.hud().tick(), native_report.ticks_verified);
    assert_eq!(
        shell.hud().replay_progress(),
        (
            native_report.ticks_verified,
            golden_tape.header().total_ticks
        )
    );
}

#[test]
fn recorded_reference_and_core_parity_tapes_match_across_backends() {
    let ref_tape = record_reference_tape(1337, [0x99; 32], 60, 120).expect("record ref tape");
    let ref_frag = encode_tape_fragment(&ref_tape).expect("encode ref fragment");

    let mut shell_gpu = WebShell::boot(WasmBackendKind::WebGpu, &ref_frag);
    let mut shell_gl = WebShell::boot(WasmBackendKind::WebGl2, &ref_frag);
    let r_gpu = shell_gpu
        .verify_loaded_reference_replay()
        .expect("verify on WebGPU shell");
    let r_gl = shell_gl
        .verify_loaded_reference_replay()
        .expect("verify on WebGL2 shell");
    let r_direct = verify_reference_tape_deep_link(&ref_frag).expect("direct ref verify");
    let r_native = verify_reference_tape(&ref_tape).expect("native ref verify");

    assert_eq!(r_gpu.final_chain_hash, r_native.final_chain_hash);
    assert_eq!(r_gl.final_chain_hash, r_native.final_chain_hash);
    assert_eq!(r_direct.final_chain_hash, r_native.final_chain_hash);
    assert_eq!(
        ref_tape.header().expected_chain_hash,
        r_native.final_chain_hash
    );
    assert_eq!(shell_gpu.hud().chain_hash(), shell_gl.hud().chain_hash());

    // Also verify a fresh CoreParity tape with non-trivial inputs.
    let cp_tape = record_core_parity_tape(
        CORE_PARITY_SEED,
        CORE_PARITY_MAP_HASH,
        CORE_PARITY_TICK_RATE_HZ,
        CORE_PARITY_DEFAULT_TICKS.min(180),
    )
    .expect("record core parity");
    let cp_frag = encode_tape_fragment(&cp_tape).expect("encode core parity frag");
    let mut shell_cp = WebShell::boot(WasmBackendKind::WebGl2, &cp_frag);
    let cp_verified = shell_cp
        .verify_loaded_core_parity_replay()
        .expect("verify core parity");
    assert_eq!(
        cp_verified.final_chain_hash,
        cp_tape.header().expected_chain_hash
    );
    assert!(matches!(
        shell_cp.replay_state(),
        ShellReplayState::Loaded {
            verified: Some(_),
            ..
        }
    ));
}
