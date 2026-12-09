//! Headless `.tape` replay verifier CLI (`replay_verify`).
//!
//! Runs natively on host targets; compiled as a no-op stub on `wasm32` so workspace
//! `wasm32-unknown-unknown` builds and clippy pass cleanly.

#[cfg(target_arch = "wasm32")]
fn main() {}

#[cfg(not(target_arch = "wasm32"))]
fn main() -> std::process::ExitCode {
    native::run()
}

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::env;
    use std::fs::{self, File};
    use std::io::Read;
    use std::path::{Path, PathBuf};
    use std::process::ExitCode;

    use owo_engine_sim::{
        DEFAULT_MAX_ENCODED_BYTES, Tape, decode_tape_fragment, hex_decode_32, hex_encode_32,
        record_reference_tape, verify_reference_tape,
    };

    enum Mode {
        VerifyFile(PathBuf),
        VerifyUrl(String),
        RecordReference {
            out_path: PathBuf,
            ticks: u64,
            seed: u64,
            tick_rate_hz: u16,
        },
        Help,
    }

    struct Config {
        mode: Mode,
        min_realtime_x: Option<u64>,
        expected_chain_hash_override: Option<[u8; 32]>,
    }

    fn usage() {
        eprintln!(
            "Usage:\n  replay_verify <path.tape> [--min-realtime-x <N>] [--expected-chain-hash <64-hex>]\n  replay_verify --url <#tape=...> [--min-realtime-x <N>] [--expected-chain-hash <64-hex>]\n  replay_verify --record-reference <out.tape> [--ticks <N>] [--seed <u64>] [--tick-rate-hz <u16>]"
        );
    }

    fn parse_args() -> Result<Config, String> {
        let args: Vec<String> = env::args().skip(1).collect();
        if args.is_empty() {
            return Err("missing arguments (use --help)".to_string());
        }

        let mut file_path: Option<PathBuf> = None;
        let mut url: Option<String> = None;
        let mut record_out: Option<PathBuf> = None;
        let mut ticks: u64 = 36_000;
        let mut seed: u64 = 0x0000_0000_0000_0539;
        let mut tick_rate_hz: u16 = 60;
        let mut min_realtime_x: Option<u64> = None;
        let mut expected_override: Option<[u8; 32]> = None;

        let mut i = 0usize;
        while i < args.len() {
            match args[i].as_str() {
                "-h" | "--help" => {
                    return Ok(Config {
                        mode: Mode::Help,
                        min_realtime_x: None,
                        expected_chain_hash_override: None,
                    });
                }
                "--url" => {
                    i += 1;
                    let val = args.get(i).ok_or("--url requires a #tape= value")?;
                    url = Some(val.clone());
                }
                "--record-reference" => {
                    i += 1;
                    let val = args
                        .get(i)
                        .ok_or("--record-reference requires an output path")?;
                    record_out = Some(PathBuf::from(val));
                }
                "--ticks" => {
                    i += 1;
                    let val = args.get(i).ok_or("--ticks requires an integer")?;
                    ticks = val
                        .parse::<u64>()
                        .map_err(|_| format!("invalid --ticks value: {val}"))?;
                }
                "--seed" => {
                    i += 1;
                    let val = args.get(i).ok_or("--seed requires a u64")?;
                    seed = val
                        .parse::<u64>()
                        .map_err(|_| format!("invalid --seed value: {val}"))?;
                }
                "--tick-rate-hz" => {
                    i += 1;
                    let val = args.get(i).ok_or("--tick-rate-hz requires a u16")?;
                    tick_rate_hz = val
                        .parse::<u16>()
                        .map_err(|_| format!("invalid --tick-rate-hz value: {val}"))?;
                }
                "--min-realtime-x" => {
                    i += 1;
                    let val = args.get(i).ok_or("--min-realtime-x requires a u64")?;
                    let parsed = val
                        .parse::<u64>()
                        .map_err(|_| format!("invalid --min-realtime-x value: {val}"))?;
                    min_realtime_x = Some(parsed);
                }
                "--expected-chain-hash" => {
                    i += 1;
                    let val = args
                        .get(i)
                        .ok_or("--expected-chain-hash requires 64 hex chars")?;
                    expected_override = Some(
                        hex_decode_32(val)
                            .map_err(|e| format!("invalid --expected-chain-hash: {e}"))?,
                    );
                }
                other if !other.starts_with('-') && file_path.is_none() => {
                    file_path = Some(PathBuf::from(other));
                }
                other => return Err(format!("unknown argument: {other}")),
            }
            i += 1;
        }

        let mode = match (record_out, url, file_path) {
            (Some(out_path), None, None) => Mode::RecordReference {
                out_path,
                ticks,
                seed,
                tick_rate_hz,
            },
            (None, Some(u), None) => Mode::VerifyUrl(u),
            (None, None, Some(p)) => Mode::VerifyFile(p),
            (None, None, None) => {
                return Err("specify a .tape path, --url, or --record-reference".to_string());
            }
            _ => {
                return Err(
                    "specify only one of <path.tape>, --url, or --record-reference".to_string(),
                );
            }
        };

        Ok(Config {
            mode,
            min_realtime_x,
            expected_chain_hash_override: expected_override,
        })
    }

    fn read_bounded_tape_file(path: &Path) -> Result<Vec<u8>, String> {
        let file =
            File::open(path).map_err(|err| format!("failed to open {}: {err}", path.display()))?;
        let meta = file
            .metadata()
            .map_err(|err| format!("failed to stat {}: {err}", path.display()))?;
        if !meta.is_file() {
            return Err(format!("{} is not a regular file", path.display()));
        }
        // Cap read at DEFAULT_MAX_ENCODED_BYTES + 1 so hostile multi-GB files fail closed without OOM.
        let cap = u64::try_from(DEFAULT_MAX_ENCODED_BYTES)
            .unwrap_or(u64::MAX)
            .saturating_add(1);
        let mut buf = Vec::new();
        file.take(cap)
            .read_to_end(&mut buf)
            .map_err(|err| format!("failed to read {}: {err}", path.display()))?;
        Ok(buf)
    }

    // Host CLI telemetry needs monotonic wall-clock elapsed time to report realtime speedup;
    // simulation logic in `owo-engine-sim` library stays 100% clock-free.
    #[allow(clippy::disallowed_types, clippy::disallowed_methods)]
    fn verify_with_timing(
        tape: &Tape,
        raw_bytes: usize,
        min_realtime_x: Option<u64>,
        expected_override: Option<[u8; 32]>,
    ) -> ExitCode {
        let start = std::time::Instant::now();
        let report = match verify_reference_tape(tape) {
            Ok(r) => r,
            Err(err) => {
                eprintln!("replay_verify: FAIL: {err}");
                return ExitCode::from(1);
            }
        };
        let elapsed = start.elapsed();

        if let Some(expected) = expected_override
            && report.final_chain_hash != expected
        {
            eprintln!(
                "replay_verify: FAIL: chain_hash mismatch against --expected-chain-hash: expected {}, actual {}",
                hex_encode_32(&expected),
                hex_encode_32(&report.final_chain_hash)
            );
            return ExitCode::from(1);
        }

        let elapsed_us = elapsed
            .as_secs()
            .saturating_mul(1_000_000)
            .saturating_add(u64::from(elapsed.subsec_micros()))
            .max(1);
        let sim_us =
            report.ticks_verified.saturating_mul(1_000_000) / u64::from(report.tick_rate_hz.max(1));
        let realtime_x = sim_us / elapsed_us;

        if let Some(min_x) = min_realtime_x
            && realtime_x < min_x
        {
            eprintln!(
                "replay_verify: FAIL: realtime_x={realtime_x}x below required --min-realtime-x={min_x}x (ticks={}, elapsed_us={elapsed_us})",
                report.ticks_verified
            );
            return ExitCode::from(1);
        }

        println!(
            "{{\"status\":\"ok\",\"ticks_verified\":{},\"tick_rate_hz\":{},\"tape_bytes\":{},\"runs\":{},\"elapsed_us\":{},\"realtime_x\":{},\"state_hash\":\"{}\",\"chain_hash\":\"{}\"}}",
            report.ticks_verified,
            report.tick_rate_hz,
            raw_bytes,
            tape.run_count(),
            elapsed_us,
            realtime_x,
            hex_encode_32(&report.final_state_hash),
            hex_encode_32(&report.final_chain_hash),
        );
        ExitCode::SUCCESS
    }

    pub fn run() -> ExitCode {
        let config = match parse_args() {
            Ok(c) => c,
            Err(msg) => {
                eprintln!("replay_verify: error: {msg}");
                usage();
                return ExitCode::from(2);
            }
        };

        match config.mode {
            Mode::Help => {
                usage();
                ExitCode::SUCCESS
            }
            Mode::RecordReference {
                out_path,
                ticks,
                seed,
                tick_rate_hz,
            } => {
                let map_hash = *blake3::hash(b"owo-engine-sim/reference-map/v1").as_bytes();
                let tape = match record_reference_tape(seed, map_hash, tick_rate_hz, ticks) {
                    Ok(t) => t,
                    Err(err) => {
                        eprintln!("replay_verify: record failed: {err}");
                        return ExitCode::from(1);
                    }
                };
                let encoded = match tape.encode() {
                    Ok(b) => b,
                    Err(err) => {
                        eprintln!("replay_verify: encode failed: {err}");
                        return ExitCode::from(1);
                    }
                };
                if let Err(err) = fs::write(&out_path, &encoded) {
                    eprintln!("replay_verify: write failed: {err}");
                    return ExitCode::from(2);
                }
                println!(
                    "{{\"status\":\"recorded\",\"ticks\":{},\"tick_rate_hz\":{},\"tape_bytes\":{},\"runs\":{},\"chain_hash\":\"{}\"}}",
                    tape.total_ticks(),
                    tape.header().tick_rate_hz,
                    encoded.len(),
                    tape.run_count(),
                    hex_encode_32(&tape.header().expected_chain_hash),
                );
                ExitCode::SUCCESS
            }
            Mode::VerifyFile(path) => {
                let raw = match read_bounded_tape_file(&path) {
                    Ok(b) => b,
                    Err(err) => {
                        eprintln!("replay_verify: {err}");
                        return ExitCode::from(2);
                    }
                };
                let tape = match Tape::decode(&raw) {
                    Ok(t) => t,
                    Err(err) => {
                        eprintln!("replay_verify: decode failed: {err}");
                        return ExitCode::from(1);
                    }
                };
                verify_with_timing(
                    &tape,
                    raw.len(),
                    config.min_realtime_x,
                    config.expected_chain_hash_override,
                )
            }
            Mode::VerifyUrl(url) => {
                let tape = match decode_tape_fragment(&url) {
                    Ok(t) => t,
                    Err(err) => {
                        eprintln!("replay_verify: decode #tape= failed: {err}");
                        return ExitCode::from(1);
                    }
                };
                verify_with_timing(
                    &tape,
                    url.len(),
                    config.min_realtime_x,
                    config.expected_chain_hash_override,
                )
            }
        }
    }
}
