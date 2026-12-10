//! Zero-import C-ABI WASM exports for `games/sxs-sandbox/` (`GAME-07`).
//!
//! Exports pure `#[unsafe(no_mangle)] pub extern "C"` entrypoints directly usable by
//! `WebAssembly.instantiateStreaming` / `WebAssembly.instantiate` with zero `wasm-bindgen`
//! dependency. All simulation, rendering, audio, Rhai scripting, and `#tape=` logic stays
//! 100% safe Rust inside [`SxsBrowserRuntime`].

#![allow(unsafe_code)]

use std::cell::RefCell;

use owo_engine_web::WasmBackendKind;
use sxs_sandbox::{SandboxMode, SxsPreset};

use crate::browser_runtime::{
    AUDIO_FRAME_SAMPLES, AUDIO_SAMPLE_RATE, IO_BUF_CAP, SxsBrowserRuntime,
};
use crate::software_renderer::{FB_BYTE_LEN, FB_HEIGHT, FB_WIDTH};

thread_local! {
    static RUNTIME: RefCell<Option<Box<SxsBrowserRuntime>>> = const { RefCell::new(None) };
}

fn with_runtime<R>(default: R, f: impl FnOnce(&mut SxsBrowserRuntime) -> R) -> R {
    RUNTIME.with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else {
            return default;
        };
        let Some(rt) = guard.as_deref_mut() else {
            return default;
        };
        f(rt)
    })
}

/// Initialize (or re-initialize) the global SxS browser runtime.
/// `backend_id`: `1` = WebGPU, `0` (or any other value) = WebGL2.
/// Returns `1` on success, `0` on failure.
#[unsafe(no_mangle)]
pub extern "C" fn sxs_init(backend_id: u32) -> u32 {
    let backend = if backend_id == 1 {
        WasmBackendKind::WebGpu
    } else {
        WasmBackendKind::WebGl2
    };
    RUNTIME.with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else {
            return 0;
        };
        match SxsBrowserRuntime::new(backend) {
            Ok(rt) => {
                *guard = Some(Box::new(rt));
                1
            }
            Err(_) => 0,
        }
    })
}

/// Reset the SxS vehicle, ghost, rewind ring, and chase camera.
/// Returns `1` on success, `0` on failure or if uninitialized.
#[unsafe(no_mangle)]
pub extern "C" fn sxs_reset() -> u32 {
    with_runtime(0, |rt| u32::from(rt.reset().is_ok()))
}

/// Advance one 60 Hz deterministic simulation tick with digital `input_bits`.
/// Returns `1` on success, `0` on failure.
#[unsafe(no_mangle)]
pub extern "C" fn sxs_step(input_bits: u32) -> u32 {
    with_runtime(0, |rt| u32::from(rt.step_bits(input_bits).is_ok()))
}

/// Advance one 60 Hz deterministic simulation tick with clamped analog milli inputs.
/// Returns `1` on success, `0` on failure.
#[unsafe(no_mangle)]
pub extern "C" fn sxs_step_analog(
    steer_milli: i32,
    throttle_milli: i32,
    brake_milli: i32,
    handbrake: u32,
) -> u32 {
    with_runtime(0, |rt| {
        u32::from(
            rt.step_analog(steer_milli, throttle_milli, brake_milli, handbrake)
                .is_ok(),
        )
    })
}

/// Render the current committed world + optional translucent ghost into the RGBA framebuffer.
/// Returns `1` on success, `0` if uninitialized.
#[unsafe(no_mangle)]
pub extern "C" fn sxs_render() -> u32 {
    with_runtime(0, |rt| {
        rt.render();
        1
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn sxs_fb_width() -> u32 {
    FB_WIDTH as u32
}

#[unsafe(no_mangle)]
pub extern "C" fn sxs_fb_height() -> u32 {
    FB_HEIGHT as u32
}

#[unsafe(no_mangle)]
pub extern "C" fn sxs_fb_len() -> u32 {
    FB_BYTE_LEN as u32
}

#[unsafe(no_mangle)]
pub extern "C" fn sxs_fb_ptr() -> *const u8 {
    with_runtime(core::ptr::null(), |rt| rt.fb_ptr())
}

#[unsafe(no_mangle)]
pub extern "C" fn sxs_hud_ptr() -> *const i32 {
    with_runtime(core::ptr::null(), |rt| rt.hud_slice().as_ptr())
}

#[unsafe(no_mangle)]
pub extern "C" fn sxs_hud_len() -> u32 {
    with_runtime(0, |rt| rt.hud_slice().len() as u32)
}

#[unsafe(no_mangle)]
pub extern "C" fn sxs_audio_sample_rate() -> u32 {
    AUDIO_SAMPLE_RATE
}

#[unsafe(no_mangle)]
pub extern "C" fn sxs_audio_ptr() -> *const f32 {
    with_runtime(core::ptr::null(), |rt| rt.audio_pcm().as_ptr())
}

#[unsafe(no_mangle)]
pub extern "C" fn sxs_audio_len() -> u32 {
    AUDIO_FRAME_SAMPLES as u32
}

#[unsafe(no_mangle)]
pub extern "C" fn sxs_io_buf_ptr() -> *mut u8 {
    with_runtime(core::ptr::null_mut(), |rt| rt.io_buf_mut_ptr())
}

#[unsafe(no_mangle)]
pub extern "C" fn sxs_io_buf_cap() -> u32 {
    IO_BUF_CAP as u32
}

/// Switch tuning preset (`0` = Default, `1` = RockCrawler, `2` = DuneRunner).
/// Returns `1` on success, `0` on invalid id or error.
#[unsafe(no_mangle)]
pub extern "C" fn sxs_set_preset(preset_id: u32) -> u32 {
    let Ok(p_u8) = u8::try_from(preset_id) else {
        return 0;
    };
    let Some(preset) = SxsPreset::from_u8(p_u8) else {
        return 0;
    };
    with_runtime(0, |rt| u32::from(rt.set_preset(preset).is_ok()))
}

/// Switch sandbox mode (`0` = FreeRoam, `1` = Checkpoint, `2` = Jump, `3` = RockCrawl).
/// Returns `1` on success, `0` on invalid id or uninitialized.
#[unsafe(no_mangle)]
pub extern "C" fn sxs_set_mode(mode_id: u32) -> u32 {
    let Ok(m_u8) = u8::try_from(mode_id) else {
        return 0;
    };
    let Some(mode) = SandboxMode::from_u8(m_u8) else {
        return 0;
    };
    with_runtime(0, |rt| {
        rt.set_mode(mode);
        1
    })
}

/// Cycle to the next sandbox mode and return its numeric discriminant (`0..=3`), or `u32::MAX` if uninitialized.
#[unsafe(no_mangle)]
pub extern "C" fn sxs_cycle_mode() -> u32 {
    with_runtime(u32::MAX, |rt| u32::from(rt.cycle_mode().to_u8()))
}

/// Toggle autonomous `driver_bot.rhai` driving (`enabled != 0`). Returns `1` on success, `0` on failure.
#[unsafe(no_mangle)]
pub extern "C" fn sxs_set_bot(enabled: u32) -> u32 {
    with_runtime(0, |rt| u32::from(rt.set_bot(enabled != 0).is_ok()))
}

/// Returns `1` if autonomous `driver_bot.rhai` driving is enabled, else `0`.
#[unsafe(no_mangle)]
pub extern "C" fn sxs_get_bot() -> u32 {
    with_runtime(0, |rt| u32::from(rt.bot_enabled()))
}

/// Hot-eval a user-edited Rhai (`no_float`) script stored in `io_buf[..len]`.
/// Returns `0` on success, or `-1` on invalid length / syntax error (writing error message into `io_buf`,
/// while retaining the Last-Known-Good AST).
#[unsafe(no_mangle)]
pub extern "C" fn sxs_eval_rhai(len: u32) -> i32 {
    with_runtime(-1, |rt| {
        let src = match rt.read_io_str(len as usize) {
            Ok(s) => s,
            Err(msg) => {
                let _ = rt.write_io_str(&msg);
                return -1;
            }
        };
        match rt.eval_rhai(&src) {
            Ok(()) => {
                let _ = rt.write_io_str("ok");
                0
            }
            Err(msg) => {
                let _ = rt.write_io_str(&msg);
                -1
            }
        }
    })
}

/// Write the active Rhai script source into `io_buf` and return its byte length.
#[unsafe(no_mangle)]
pub extern "C" fn sxs_get_script_source() -> u32 {
    with_runtime(0, |rt| {
        let src = rt.active_script_source().to_owned();
        rt.write_io_str(&src) as u32
    })
}

/// Write the last error message (if any) into `io_buf` and return its byte length.
#[unsafe(no_mangle)]
pub extern "C" fn sxs_get_last_error() -> u32 {
    with_runtime(0, |rt| {
        let err = rt.last_error().to_owned();
        rt.write_io_str(&err) as u32
    })
}

/// Load a `#tape=` URL or fragment from `io_buf[..len]` to spawn a synchronized ghost racer.
/// Returns decoded tick count (`>= 0`) on success, or `-1` on invalid length / corrupt tape.
#[unsafe(no_mangle)]
pub extern "C" fn sxs_load_tape(len: u32) -> i32 {
    with_runtime(-1, |rt| {
        let frag = match rt.read_io_str(len as usize) {
            Ok(s) => s,
            Err(msg) => {
                let _ = rt.write_io_str(&msg);
                return -1;
            }
        };
        match rt.load_tape_fragment(&frag) {
            Ok(ticks) => i32::try_from(ticks).unwrap_or(i32::MAX),
            Err(msg) => {
                let _ = rt.write_io_str(&msg);
                -1
            }
        }
    })
}

/// Export the recorded player run as `#tape=<base64url>` into `io_buf` and return its byte length.
#[unsafe(no_mangle)]
pub extern "C" fn sxs_export_tape() -> u32 {
    with_runtime(0, |rt| match rt.export_tape_fragment() {
        Ok(frag) => rt.write_io_str(&frag) as u32,
        Err(msg) => {
            let _ = rt.write_io_str(&msg);
            0
        }
    })
}

/// Write compact JSON (`SxsPlayEventSummary`) into `io_buf` and return its byte length.
#[unsafe(no_mangle)]
pub extern "C" fn sxs_play_observe() -> u32 {
    with_runtime(0, |rt| {
        let json = rt.play_observe_json();
        rt.write_io_str(&json) as u32
    })
}

/// Drive `ticks` steps via canonical `owo_engine_play_act` `InputSnapshot`, write observe JSON
/// into `io_buf`, and return its byte length (`0` on error).
#[unsafe(no_mangle)]
pub extern "C" fn sxs_play_act(buttons: u32, move_x: i32, move_z: i32, ticks: u32) -> u32 {
    let mx = i16::try_from(move_x.clamp(i32::from(i16::MIN), i32::from(i16::MAX))).unwrap_or(0);
    let mz = i16::try_from(move_z.clamp(i32::from(i16::MIN), i32::from(i16::MAX))).unwrap_or(0);
    with_runtime(0, |rt| match rt.play_act(buttons, mx, mz, ticks) {
        Ok(json) => rt.write_io_str(&json) as u32,
        Err(msg) => {
            let _ = rt.write_io_str(&msg);
            0
        }
    })
}

/// Rewind to `target_tick` using the bounded `SnapshotRing`, write observe JSON into `io_buf`,
/// and return its byte length (`>= 0`) or `-1` if `target_tick` is out of range.
#[unsafe(no_mangle)]
pub extern "C" fn sxs_play_rewind(target_tick: u32) -> i32 {
    with_runtime(-1, |rt| match rt.play_rewind(u64::from(target_tick)) {
        Ok(json) => rt.write_io_str(&json) as i32,
        Err(msg) => {
            let _ = rt.write_io_str(&msg);
            -1
        }
    })
}

/// Write the 64-char hex `state_hash` into `io_buf` and return its byte length (`64`).
#[unsafe(no_mangle)]
pub extern "C" fn sxs_state_hash_hex() -> u32 {
    with_runtime(0, |rt| {
        let hex = rt.state_hash_hex();
        rt.write_io_str(&hex) as u32
    })
}

/// Write the 64-char hex `chain_hash` into `io_buf` and return its byte length (`64`).
#[unsafe(no_mangle)]
pub extern "C" fn sxs_chain_hash_hex() -> u32 {
    with_runtime(0, |rt| {
        let hex = rt.chain_hash_hex();
        rt.write_io_str(&hex) as u32
    })
}
