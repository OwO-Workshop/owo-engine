//! Native `GAME-06` 4-biome golden `.tape` corpus recorder/verifier and 1M-tick autonomous
//! SxS agent fuzzing soak CLI.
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

    use owo_engine_sim::{DEFAULT_MAX_ENCODED_BYTES, hex_encode_32};
    use sxs_sandbox::{
        BIOME_COUNT, GOLDEN_BIOME_DEFAULT_TICKS, GoldenBiomeReport, GoldenBiomeScenario,
        SXS_SOAK_DEFAULT_TICKS, SXS_SOAK_SEED, aggregate_golden_corpus_hash,
        record_biome_golden_tape, run_sxs_autonomous_soak, verify_biome_golden_tape_bytes,
    };

    enum Mode {
        RecordDir {
            out_dir: PathBuf,
            ticks: u64,
        },
        VerifyDir {
            dir: PathBuf,
            target: String,
            backend: String,
            out_path: Option<PathBuf>,
        },
        Soak {
            ticks: u64,
            seed: u64,
            target: String,
            backend: String,
            out_path: Option<PathBuf>,
        },
        Help,
    }

    fn usage() {
        eprintln!(
            "Usage:\n  sxs_golden --record-dir <dir> [--ticks <N>]\n  sxs_golden --verify-dir <dir> [--target <name>] [--backend <name>] [--out <file.json>]\n  sxs_golden --soak [--ticks <N>] [--seed <u64>] [--target <name>] [--backend <name>] [--out <file.json>]"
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

        let mut record_dir: Option<PathBuf> = None;
        let mut verify_dir: Option<PathBuf> = None;
        let mut is_soak = false;
        let mut ticks: Option<u64> = None;
        let mut seed: u64 = SXS_SOAK_SEED;
        let mut target = default_target();
        let mut backend = default_backend();
        let mut out_path: Option<PathBuf> = None;

        let mut i = 0usize;
        while i < args.len() {
            match args[i].as_str() {
                "-h" | "--help" => return Ok(Mode::Help),
                "--record-dir" => {
                    i += 1;
                    let val = args.get(i).ok_or("--record-dir requires a path")?;
                    record_dir = Some(PathBuf::from(val));
                }
                "--verify-dir" => {
                    i += 1;
                    let val = args.get(i).ok_or("--verify-dir requires a path")?;
                    verify_dir = Some(PathBuf::from(val));
                }
                "--soak" => is_soak = true,
                "--ticks" => {
                    i += 1;
                    let val = args.get(i).ok_or("--ticks requires a u64")?;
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
                other => return Err(format!("unknown argument: {other}")),
            }
            i += 1;
        }

        let modes =
            u8::from(record_dir.is_some()) + u8::from(verify_dir.is_some()) + u8::from(is_soak);
        if modes != 1 {
            return Err("specify exactly one of --record-dir, --verify-dir, or --soak".to_string());
        }

        if let Some(out_dir) = record_dir {
            Ok(Mode::RecordDir {
                out_dir,
                ticks: ticks.unwrap_or(GOLDEN_BIOME_DEFAULT_TICKS),
            })
        } else if let Some(dir) = verify_dir {
            Ok(Mode::VerifyDir {
                dir,
                target,
                backend,
                out_path,
            })
        } else {
            Ok(Mode::Soak {
                ticks: ticks.unwrap_or(SXS_SOAK_DEFAULT_TICKS),
                seed,
                target,
                backend,
                out_path,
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
                eprintln!("sxs_golden: error: {msg}");
                usage();
                return ExitCode::from(2);
            }
        };

        match mode {
            Mode::Help => {
                usage();
                ExitCode::SUCCESS
            }
            Mode::RecordDir { out_dir, ticks } => {
                if let Err(err) = fs::create_dir_all(&out_dir) {
                    eprintln!("sxs_golden: failed to create {}: {err}", out_dir.display());
                    return ExitCode::from(2);
                }
                for scenario in GoldenBiomeScenario::ALL {
                    let tape = match record_biome_golden_tape(scenario.biome, ticks) {
                        Ok(t) => t,
                        Err(err) => {
                            eprintln!("sxs_golden: record {} failed: {err}", scenario.filename);
                            return ExitCode::from(1);
                        }
                    };
                    let encoded = match tape.encode() {
                        Ok(b) => b,
                        Err(err) => {
                            eprintln!("sxs_golden: encode {} failed: {err}", scenario.filename);
                            return ExitCode::from(1);
                        }
                    };
                    let out_path = out_dir.join(scenario.filename);
                    if let Err(err) = fs::write(&out_path, &encoded) {
                        eprintln!("sxs_golden: write {} failed: {err}", out_path.display());
                        return ExitCode::from(2);
                    }
                    println!(
                        "RECORDED: {} ticks={} runs={} bytes={} chain_hash={}",
                        scenario.filename,
                        tape.total_ticks(),
                        tape.run_count(),
                        encoded.len(),
                        hex_encode_32(&tape.header().expected_chain_hash),
                    );
                }
                ExitCode::SUCCESS
            }
            Mode::VerifyDir {
                dir,
                target,
                backend,
                out_path,
            } => {
                let mut reports: [Option<GoldenBiomeReport>; BIOME_COUNT] = [None; BIOME_COUNT];
                let mut entries_json = Vec::with_capacity(BIOME_COUNT);

                for scenario in GoldenBiomeScenario::ALL {
                    let path = dir.join(scenario.filename);
                    let raw = match read_bounded_tape(&path) {
                        Ok(b) => b,
                        Err(err) => {
                            eprintln!("sxs_golden: {err}");
                            return ExitCode::from(1);
                        }
                    };
                    let tape_blake3 = *blake3::hash(&raw).as_bytes();
                    let report = match verify_biome_golden_tape_bytes(&raw) {
                        Ok(r) => r,
                        Err(err) => {
                            eprintln!("sxs_golden: verify {} failed: {err}", scenario.filename);
                            return ExitCode::from(1);
                        }
                    };
                    if report.biome != scenario.biome {
                        eprintln!(
                            "sxs_golden: biome mismatch in {} (got {}, expected {})",
                            scenario.filename,
                            report.biome.slug(),
                            scenario.biome.slug(),
                        );
                        return ExitCode::from(1);
                    }
                    reports[scenario.biome.index()] = Some(report);
                    entries_json.push(format!(
                        "    {{\n      \"biome\": \"{}\",\n      \"filename\": \"{}\",\n      \"ticks_verified\": {},\n      \"tick_rate_hz\": {},\n      \"tape_bytes\": {},\n      \"tape_blake3\": \"{}\",\n      \"state_hash\": \"{}\",\n      \"chain_hash\": \"{}\",\n      \"max_compression_bits\": {}\n    }}",
                        json_escape(report.biome.slug()),
                        json_escape(scenario.filename),
                        report.ticks_verified,
                        report.tick_rate_hz,
                        raw.len(),
                        hex_encode_32(&tape_blake3),
                        hex_encode_32(&report.final_state_hash),
                        hex_encode_32(&report.final_chain_hash),
                        report.max_compression_bits,
                    ));
                }

                let resolved = [
                    reports[0].expect("biome 0 verified"),
                    reports[1].expect("biome 1 verified"),
                    reports[2].expect("biome 2 verified"),
                    reports[3].expect("biome 3 verified"),
                ];
                let corpus_hash = aggregate_golden_corpus_hash(&resolved);

                let payload = format!(
                    "{{\n  \"status\": \"ok\",\n  \"target\": \"{}\",\n  \"backend\": \"{}\",\n  \"biomes_verified\": {},\n  \"corpus_hash\": \"{}\",\n  \"biomes\": [\n{}\n  ]\n}}\n",
                    json_escape(&target),
                    json_escape(&backend),
                    BIOME_COUNT,
                    hex_encode_32(&corpus_hash),
                    entries_json.join(",\n"),
                );
                if let Some(out) = out_path
                    && let Err(err) = fs::write(&out, &payload)
                {
                    eprintln!("sxs_golden: failed to write {}: {err}", out.display());
                    return ExitCode::from(2);
                }
                print!("{payload}");
                ExitCode::SUCCESS
            }
            Mode::Soak {
                ticks,
                seed,
                target,
                backend,
                out_path,
            } => {
                let report = match run_sxs_autonomous_soak(ticks, seed) {
                    Ok(r) => r,
                    Err(err) => {
                        eprintln!("sxs_golden: soak failed: {err}");
                        return ExitCode::from(1);
                    }
                };
                if report.fixed_point_faults != 0
                    || report.invariant_violations != 0
                    || (ticks >= 10_000 && report.visited_biomes_mask != 0b1111)
                {
                    eprintln!(
                        "sxs_golden: soak FAIL faults={} inv={} biomes={:#06b}",
                        report.fixed_point_faults,
                        report.invariant_violations,
                        report.visited_biomes_mask,
                    );
                    return ExitCode::from(1);
                }
                let payload = format!(
                    "{{\n  \"status\": \"ok\",\n  \"target\": \"{}\",\n  \"backend\": \"{}\",\n  \"ticks\": {},\n  \"seed\": {},\n  \"visited_biomes_mask\": {},\n  \"biome_transitions\": {},\n  \"checkpoints_crossed\": {},\n  \"laps_completed\": {},\n  \"adversarial_perturbations\": {},\n  \"respawns\": {},\n  \"fixed_point_faults\": {},\n  \"invariant_violations\": {},\n  \"max_compression_bits\": {},\n  \"state_hash\": \"{}\",\n  \"chain_hash\": \"{}\"\n}}\n",
                    json_escape(&target),
                    json_escape(&backend),
                    report.ticks,
                    report.seed,
                    report.visited_biomes_mask,
                    report.biome_transitions,
                    report.checkpoints_crossed,
                    report.laps_completed,
                    report.adversarial_perturbations,
                    report.respawns,
                    report.fixed_point_faults,
                    report.invariant_violations,
                    report.max_compression_bits,
                    hex_encode_32(&report.state_hash),
                    hex_encode_32(&report.chain_hash),
                );
                if let Some(out) = out_path
                    && let Err(err) = fs::write(&out, &payload)
                {
                    eprintln!("sxs_golden: failed to write {}: {err}", out.display());
                    return ExitCode::from(2);
                }
                print!("{payload}");
                ExitCode::SUCCESS
            }
        }
    }
}
