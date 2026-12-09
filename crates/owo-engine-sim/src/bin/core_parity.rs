//! Native Core Parity Fixture runner, golden `.tape` corpus verifier, and `replay_bisect` CLI.
//!
//! Compiled as a no-op stub on `wasm32` so workspace `wasm32-unknown-unknown` builds pass cleanly.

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
        BisectOutcome, CORE_PARITY_DEFAULT_TICKS, CORE_PARITY_MAP_HASH, CORE_PARITY_SEED,
        CORE_PARITY_TICK_RATE_HZ, CoreParityInput, CoreParityWorld, DEFAULT_MAX_ENCODED_BYTES,
        Tape, hex_encode_32, record_core_parity_tape, replay_bisect, verify_core_parity_tape,
        verify_reference_tape,
    };

    enum Mode {
        RunTape {
            tape_path: PathBuf,
            target: String,
            backend: String,
            out_path: Option<PathBuf>,
        },
        VerifyGoldenDir(PathBuf),
        RecordCoreParity {
            out_path: PathBuf,
            ticks: u64,
            seed: u64,
        },
        BisectDemo {
            ticks: u64,
            fault_tick: u64,
        },
        Help,
    }

    fn usage() {
        eprintln!(
            "Usage:\n  core_parity --tape <path.tape> [--target <name>] [--backend <name>] [--out <file.json>]\n  core_parity --verify-golden-dir <dir>\n  core_parity --record-core-parity <out.tape> [--ticks <N>] [--seed <u64>]\n  core_parity --bisect-demo [--ticks <N>] [--fault-tick <T>]"
        );
    }

    fn default_target() -> String {
        format!("{}-{}", env::consts::ARCH, env::consts::OS)
    }

    fn default_backend() -> String {
        if env::consts::OS == "macos" {
            "metal".to_string()
        } else {
            "lavapipe".to_string()
        }
    }

    fn parse_args() -> Result<Mode, String> {
        let args: Vec<String> = env::args().skip(1).collect();
        if args.is_empty() {
            return Err("missing arguments (use --help)".to_string());
        }

        let mut tape_path: Option<PathBuf> = None;
        let mut golden_dir: Option<PathBuf> = None;
        let mut record_out: Option<PathBuf> = None;
        let mut bisect_demo = false;
        let mut target = default_target();
        let mut backend = default_backend();
        let mut out_path: Option<PathBuf> = None;
        let mut ticks: Option<u64> = None;
        let mut seed: u64 = CORE_PARITY_SEED;
        let mut fault_tick: u64 = 42_137;

        let mut i = 0usize;
        while i < args.len() {
            match args[i].as_str() {
                "-h" | "--help" => return Ok(Mode::Help),
                "--tape" => {
                    i += 1;
                    let val = args.get(i).ok_or("--tape requires a path")?;
                    tape_path = Some(PathBuf::from(val));
                }
                "--target" => {
                    i += 1;
                    target = args.get(i).ok_or("--target requires a value")?.clone();
                }
                "--backend" => {
                    i += 1;
                    backend = args.get(i).ok_or("--backend requires a value")?.clone();
                }
                "--out" => {
                    i += 1;
                    let val = args.get(i).ok_or("--out requires a path")?;
                    out_path = Some(PathBuf::from(val));
                }
                "--verify-golden-dir" => {
                    i += 1;
                    let val = args.get(i).ok_or("--verify-golden-dir requires a dir")?;
                    golden_dir = Some(PathBuf::from(val));
                }
                "--record-core-parity" => {
                    i += 1;
                    let val = args.get(i).ok_or("--record-core-parity requires a path")?;
                    record_out = Some(PathBuf::from(val));
                }
                "--bisect-demo" => {
                    bisect_demo = true;
                }
                "--ticks" => {
                    i += 1;
                    let val = args.get(i).ok_or("--ticks requires an integer")?;
                    ticks = Some(
                        val.parse::<u64>()
                            .map_err(|_| format!("invalid --ticks value: {val}"))?,
                    );
                }
                "--seed" => {
                    i += 1;
                    let val = args.get(i).ok_or("--seed requires a u64")?;
                    seed = val
                        .parse::<u64>()
                        .map_err(|_| format!("invalid --seed value: {val}"))?;
                }
                "--fault-tick" => {
                    i += 1;
                    let val = args.get(i).ok_or("--fault-tick requires a u64")?;
                    fault_tick = val
                        .parse::<u64>()
                        .map_err(|_| format!("invalid --fault-tick value: {val}"))?;
                }
                other => return Err(format!("unknown argument: {other}")),
            }
            i += 1;
        }

        let modes_selected = u8::from(tape_path.is_some())
            + u8::from(golden_dir.is_some())
            + u8::from(record_out.is_some())
            + u8::from(bisect_demo);
        if modes_selected != 1 {
            return Err(
                "specify exactly one of --tape, --verify-golden-dir, --record-core-parity, or --bisect-demo"
                    .to_string(),
            );
        }

        if let Some(p) = tape_path {
            Ok(Mode::RunTape {
                tape_path: p,
                target,
                backend,
                out_path,
            })
        } else if let Some(d) = golden_dir {
            Ok(Mode::VerifyGoldenDir(d))
        } else if let Some(p) = record_out {
            Ok(Mode::RecordCoreParity {
                out_path: p,
                ticks: ticks.unwrap_or(CORE_PARITY_DEFAULT_TICKS),
                seed,
            })
        } else {
            Ok(Mode::BisectDemo {
                ticks: ticks.unwrap_or(65_536),
                fault_tick,
            })
        }
    }

    fn json_escape(s: &str) -> String {
        let mut out = String::with_capacity(s.len());
        for ch in s.chars() {
            match ch {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                c if c.is_control() => out.push_str(&format!("\\u{:04x}", u32::from(c))),
                c => out.push(c),
            }
        }
        out
    }

    fn read_bounded_tape(path: &Path) -> Result<Vec<u8>, String> {
        let file =
            File::open(path).map_err(|err| format!("failed to open {}: {err}", path.display()))?;
        let meta = file
            .metadata()
            .map_err(|err| format!("failed to stat {}: {err}", path.display()))?;
        if !meta.is_file() {
            return Err(format!("{} is not a regular file", path.display()));
        }
        let cap = u64::try_from(DEFAULT_MAX_ENCODED_BYTES)
            .unwrap_or(u64::MAX)
            .saturating_add(1);
        let mut buf = Vec::new();
        file.take(cap)
            .read_to_end(&mut buf)
            .map_err(|err| format!("failed to read {}: {err}", path.display()))?;
        Ok(buf)
    }

    pub fn run() -> ExitCode {
        let mode = match parse_args() {
            Ok(m) => m,
            Err(msg) => {
                eprintln!("core_parity: error: {msg}");
                usage();
                return ExitCode::from(2);
            }
        };

        match mode {
            Mode::Help => {
                usage();
                ExitCode::SUCCESS
            }
            Mode::RunTape {
                tape_path,
                target,
                backend,
                out_path,
            } => {
                let raw = match read_bounded_tape(&tape_path) {
                    Ok(b) => b,
                    Err(err) => {
                        eprintln!("core_parity: {err}");
                        return ExitCode::from(2);
                    }
                };
                let tape_blake3 = *blake3::hash(&raw).as_bytes();
                let tape = match Tape::decode(&raw) {
                    Ok(t) => t,
                    Err(err) => {
                        eprintln!("core_parity: decode failed: {err}");
                        return ExitCode::from(1);
                    }
                };
                let report = match verify_core_parity_tape(&tape) {
                    Ok(r) => r,
                    Err(err) => {
                        eprintln!("core_parity: verify failed: {err}");
                        return ExitCode::from(1);
                    }
                };
                let payload = format!(
                    "{{\n  \"status\": \"ok\",\n  \"target\": \"{}\",\n  \"backend\": \"{}\",\n  \"ticks_verified\": {},\n  \"tick_rate_hz\": {},\n  \"runs\": {},\n  \"tape_bytes\": {},\n  \"tape_blake3\": \"{}\",\n  \"state_hash\": \"{}\",\n  \"chain_hash\": \"{}\"\n}}\n",
                    json_escape(&target),
                    json_escape(&backend),
                    report.ticks_verified,
                    report.tick_rate_hz,
                    tape.run_count(),
                    raw.len(),
                    hex_encode_32(&tape_blake3),
                    hex_encode_32(&report.final_state_hash),
                    hex_encode_32(&report.final_chain_hash),
                );
                if let Some(out) = out_path
                    && let Err(err) = fs::write(&out, &payload)
                {
                    eprintln!("core_parity: failed to write {}: {err}", out.display());
                    return ExitCode::from(2);
                }
                print!("{payload}");
                ExitCode::SUCCESS
            }
            Mode::VerifyGoldenDir(dir) => {
                let entries = match fs::read_dir(&dir) {
                    Ok(e) => e,
                    Err(err) => {
                        eprintln!("core_parity: failed to read dir {}: {err}", dir.display());
                        return ExitCode::from(2);
                    }
                };
                let mut paths: Vec<PathBuf> = Vec::new();
                for entry in entries {
                    let entry = match entry {
                        Ok(e) => e,
                        Err(err) => {
                            eprintln!("core_parity: dir entry error: {err}");
                            return ExitCode::from(2);
                        }
                    };
                    let p = entry.path();
                    if p.extension().and_then(|e| e.to_str()) == Some("tape") {
                        paths.push(p);
                    }
                }
                paths.sort();
                if paths.is_empty() {
                    eprintln!("core_parity: no .tape files found in {}", dir.display());
                    return ExitCode::from(1);
                }
                let mut verified = 0usize;
                for path in &paths {
                    let raw = match read_bounded_tape(path) {
                        Ok(b) => b,
                        Err(err) => {
                            eprintln!("core_parity: {err}");
                            return ExitCode::from(1);
                        }
                    };
                    let tape = match Tape::decode(&raw) {
                        Ok(t) => t,
                        Err(err) => {
                            eprintln!("core_parity: decode {} failed: {err}", path.display());
                            return ExitCode::from(1);
                        }
                    };
                    let res = if tape.header().map_hash == CORE_PARITY_MAP_HASH {
                        verify_core_parity_tape(&tape)
                    } else {
                        verify_reference_tape(&tape)
                    };
                    match res {
                        Ok(r) => {
                            verified += 1;
                            println!(
                                "GOLDEN PASS: {} ticks={} chain_hash={}",
                                path.file_name()
                                    .and_then(|n| n.to_str())
                                    .unwrap_or("unknown"),
                                r.ticks_verified,
                                hex_encode_32(&r.final_chain_hash),
                            );
                        }
                        Err(err) => {
                            eprintln!("GOLDEN FAIL: {}: {err}", path.display());
                            return ExitCode::from(1);
                        }
                    }
                }
                println!("GOLDEN CORPUS PASS: verified={verified}");
                ExitCode::SUCCESS
            }
            Mode::RecordCoreParity {
                out_path,
                ticks,
                seed,
            } => {
                let tape = match record_core_parity_tape(
                    seed,
                    CORE_PARITY_MAP_HASH,
                    CORE_PARITY_TICK_RATE_HZ,
                    ticks,
                ) {
                    Ok(t) => t,
                    Err(err) => {
                        eprintln!("core_parity: record failed: {err}");
                        return ExitCode::from(1);
                    }
                };
                let encoded = match tape.encode() {
                    Ok(b) => b,
                    Err(err) => {
                        eprintln!("core_parity: encode failed: {err}");
                        return ExitCode::from(1);
                    }
                };
                if let Err(err) = fs::write(&out_path, &encoded) {
                    eprintln!("core_parity: write failed: {err}");
                    return ExitCode::from(2);
                }
                println!(
                    "{{\"status\":\"recorded\",\"ticks\":{},\"runs\":{},\"tape_bytes\":{},\"chain_hash\":\"{}\"}}",
                    tape.total_ticks(),
                    tape.run_count(),
                    encoded.len(),
                    hex_encode_32(&tape.header().expected_chain_hash),
                );
                ExitCode::SUCCESS
            }
            Mode::BisectDemo { ticks, fault_tick } => {
                let tape = match record_core_parity_tape(
                    CORE_PARITY_SEED,
                    CORE_PARITY_MAP_HASH,
                    CORE_PARITY_TICK_RATE_HZ,
                    ticks,
                ) {
                    Ok(t) => t,
                    Err(err) => {
                        eprintln!("core_parity: bisect tape record failed: {err}");
                        return ExitCode::from(1);
                    }
                };
                let report = match replay_bisect(
                    &tape,
                    CoreParityWorld::new,
                    CoreParityInput::from_le_bytes,
                    |tick, world| {
                        if tick == fault_tick {
                            world.vel_y ^= 1;
                        }
                    },
                ) {
                    Ok(r) => r,
                    Err(err) => {
                        eprintln!("core_parity: replay_bisect failed: {err}");
                        return ExitCode::from(1);
                    }
                };
                match report.outcome {
                    BisectOutcome::Diverged(div) => {
                        let diffs_json: Vec<String> = div
                            .diffs
                            .iter()
                            .map(|d| {
                                format!(
                                    "{{\"system\":\"{}\",\"field\":\"{}\",\"expected\":\"{}\",\"actual\":\"{}\"}}",
                                    json_escape(d.system),
                                    json_escape(d.field),
                                    json_escape(&d.expected),
                                    json_escape(&d.actual),
                                )
                            })
                            .collect();
                        println!(
                            "{{\"status\":\"diverged\",\"total_ticks\":{},\"probes\":{},\"tick\":{},\"expected_chain_hash\":\"{}\",\"actual_chain_hash\":\"{}\",\"diffs\":[{}]}}",
                            report.total_ticks,
                            report.probes,
                            div.tick,
                            hex_encode_32(&div.expected_chain_hash),
                            hex_encode_32(&div.actual_chain_hash),
                            diffs_json.join(","),
                        );
                        ExitCode::SUCCESS
                    }
                    BisectOutcome::NoDivergence => {
                        println!(
                            "{{\"status\":\"clean\",\"total_ticks\":{},\"probes\":{}}}",
                            report.total_ticks, report.probes
                        );
                        ExitCode::SUCCESS
                    }
                }
            }
        }
    }
}
