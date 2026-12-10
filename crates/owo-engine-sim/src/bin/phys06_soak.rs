//! Native `PHYS-06` 60 Hz vs. 120 Hz suspension stability benchmark & 1M-tick parity soak CLI.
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
    use std::fs;
    use std::path::PathBuf;
    use std::process::ExitCode;

    use owo_engine_sim::{
        FIXED_DT, FIXED_DT_HZ, LOCKED_SUBSTEP_RATE, PHYS06_SOAK_DEFAULT_TICKS, PHYS06_SOAK_SEED,
        SubstepRate, SubstepStabilityMetrics, TimestepConfig, hex_encode_32, run_phys06_soak,
        run_substep_stability_bench,
    };

    enum Mode {
        Bench {
            out_path: Option<PathBuf>,
        },
        Soak {
            rate: SubstepRate,
            ticks: u64,
            seed: u64,
            target: String,
            backend: String,
            out_path: Option<PathBuf>,
        },
        ValidateRate(u16),
        Help,
    }

    fn usage() {
        eprintln!(
            "Usage:\n  phys06_soak --bench [--out <file.json>]\n  phys06_soak --soak [--rate <60|120>] [--ticks <N>] [--seed <u64>] [--target <name>] [--backend <name>] [--out <file.json>]\n  phys06_soak --validate-rate <hz>"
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

        let mut is_bench = false;
        let mut is_soak = false;
        let mut validate_rate: Option<u16> = None;
        let mut rate = LOCKED_SUBSTEP_RATE;
        let mut ticks = PHYS06_SOAK_DEFAULT_TICKS;
        let mut seed = PHYS06_SOAK_SEED;
        let mut target = default_target();
        let mut backend = default_backend();
        let mut out_path: Option<PathBuf> = None;

        let mut i = 0usize;
        while i < args.len() {
            match args[i].as_str() {
                "-h" | "--help" => return Ok(Mode::Help),
                "--bench" => is_bench = true,
                "--soak" => is_soak = true,
                "--validate-rate" => {
                    i += 1;
                    let val = args.get(i).ok_or("--validate-rate requires a u16 Hz")?;
                    validate_rate = Some(
                        val.parse::<u16>()
                            .map_err(|_| format!("invalid --validate-rate value: {val}"))?,
                    );
                }
                "--rate" => {
                    i += 1;
                    let val = args.get(i).ok_or("--rate requires 60 or 120")?;
                    let hz = val
                        .parse::<u16>()
                        .map_err(|_| format!("invalid --rate value: {val}"))?;
                    rate = SubstepRate::from_hz(hz).map_err(|e| e.to_string())?;
                }
                "--ticks" => {
                    i += 1;
                    let val = args.get(i).ok_or("--ticks requires a u64")?;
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

        let modes = u8::from(is_bench) + u8::from(is_soak) + u8::from(validate_rate.is_some());
        if modes != 1 {
            return Err("specify exactly one of --bench, --soak, or --validate-rate".to_string());
        }

        if is_bench {
            Ok(Mode::Bench { out_path })
        } else if let Some(hz) = validate_rate {
            Ok(Mode::ValidateRate(hz))
        } else {
            Ok(Mode::Soak {
                rate,
                ticks,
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

    fn metrics_json(m: SubstepStabilityMetrics) -> String {
        format!(
            concat!(
                "    {{\n",
                "      \"rate_hz\": {},\n",
                "      \"substeps_per_frame\": {},\n",
                "      \"drop_peak_compression_bits\": {},\n",
                "      \"drop_bump_stop_frames\": {},\n",
                "      \"drop_peak_rebound_y_bits\": {},\n",
                "      \"drop_settle_frame\": {},\n",
                "      \"crawl_z_progress_bits\": {},\n",
                "      \"crawl_max_force_clamp_frames\": {},\n",
                "      \"crawl_min_up_y_bits\": {},\n",
                "      \"jump_peak_compression_bits\": {},\n",
                "      \"jump_peak_height_bits\": {},\n",
                "      \"jump_airborne_frames\": {},\n",
                "      \"invariant_violations\": {},\n",
                "      \"saturation_faults\": {}\n",
                "    }}"
            ),
            m.rate_hz,
            m.substeps_per_frame,
            m.drop_peak_compression_bits,
            m.drop_bump_stop_frames,
            m.drop_peak_rebound_y_bits,
            m.drop_settle_frame,
            m.crawl_z_progress_bits,
            m.crawl_max_force_clamp_frames,
            m.crawl_min_up_y_bits,
            m.jump_peak_compression_bits,
            m.jump_peak_height_bits,
            m.jump_airborne_frames,
            m.invariant_violations,
            m.saturation_faults,
        )
    }

    pub fn run() -> ExitCode {
        let mode = match parse_args() {
            Ok(m) => m,
            Err(msg) => {
                eprintln!("phys06_soak: error: {msg}");
                usage();
                return ExitCode::from(2);
            }
        };

        match mode {
            Mode::Help => {
                usage();
                ExitCode::SUCCESS
            }
            Mode::ValidateRate(hz) => match SubstepRate::from_hz(hz) {
                Ok(r) => {
                    let cfg = TimestepConfig::for_rate(r);
                    println!(
                        "{{\"status\":\"ok\",\"rate_hz\":{},\"dt_bits\":{},\"dt_micros\":{},\"max_substeps_per_frame\":{}}}",
                        cfg.rate().hz(),
                        cfg.dt_fixed().to_bits(),
                        cfg.dt_micros(),
                        cfg.max_substeps_per_frame(),
                    );
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("phys06_soak: invalid rate: {err}");
                    ExitCode::from(2)
                }
            },
            Mode::Bench { out_path } => {
                let m60 = run_substep_stability_bench(SubstepRate::Hz60);
                let m120 = run_substep_stability_bench(SubstepRate::Hz120);
                let payload = format!(
                    "{{\n  \"status\": \"ok\",\n  \"locked_rate_hz\": {},\n  \"locked_fixed_dt_bits\": {},\n  \"profiles\": [\n{},\n{}\n  ]\n}}\n",
                    FIXED_DT_HZ,
                    FIXED_DT.to_bits(),
                    metrics_json(m60),
                    metrics_json(m120),
                );
                if let Some(out) = out_path
                    && let Err(err) = fs::write(&out, &payload)
                {
                    eprintln!("phys06_soak: failed to write {}: {err}", out.display());
                    return ExitCode::from(2);
                }
                print!("{payload}");
                if m60.invariant_violations != 0
                    || m60.saturation_faults != 0
                    || m120.invariant_violations != 0
                    || m120.saturation_faults != 0
                {
                    return ExitCode::from(1);
                }
                ExitCode::SUCCESS
            }
            Mode::Soak {
                rate,
                ticks,
                seed,
                target,
                backend,
                out_path,
            } => {
                let report = match run_phys06_soak(rate, ticks, seed) {
                    Ok(r) => r,
                    Err(err) => {
                        eprintln!("phys06_soak: soak failed: {err}");
                        return ExitCode::from(1);
                    }
                };
                let ok = report.saturation_faults == 0 && report.invariant_violations == 0;
                let status = if ok { "ok" } else { "failed" };
                let payload = format!(
                    "{{\n  \"status\": \"{}\",\n  \"target\": \"{}\",\n  \"backend\": \"{}\",\n  \"rate_hz\": {},\n  \"ticks_executed\": {},\n  \"seed\": {},\n  \"state_hash\": \"{}\",\n  \"chain_hash\": \"{}\",\n  \"saturation_faults\": {},\n  \"invariant_violations\": {},\n  \"drivetrain_switches\": {},\n  \"grounded_wheel_ticks\": {}\n}}\n",
                    status,
                    json_escape(&target),
                    json_escape(&backend),
                    report.rate_hz,
                    report.ticks_executed,
                    report.seed,
                    hex_encode_32(&report.state_hash),
                    hex_encode_32(&report.chain_hash),
                    report.saturation_faults,
                    report.invariant_violations,
                    report.drivetrain_switches,
                    report.grounded_wheel_ticks,
                );
                if let Some(out) = out_path
                    && let Err(err) = fs::write(&out, &payload)
                {
                    eprintln!("phys06_soak: failed to write {}: {err}", out.display());
                    return ExitCode::from(2);
                }
                print!("{payload}");
                if !ok {
                    eprintln!(
                        "phys06_soak: FAIL saturation_faults={} invariant_violations={}",
                        report.saturation_faults, report.invariant_violations
                    );
                    return ExitCode::from(1);
                }
                ExitCode::SUCCESS
            }
        }
    }
}
