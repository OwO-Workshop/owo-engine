# Repo ADR-0002: Physics Sub-Step Rate & Locked `FIXED_DT` (`60 Hz` vs. `120 Hz`)

> Repo-local ADR (`docs/adr/0002`, distinct from `.owo-spec` Privacy Gate `ADR-0002`).

- **Status:** Accepted (Locked in `PHYS-06`)
- **Date:** 2026-12-10
- **Ticket:** `#39` (`PHYS-06` — Physics sub-step rate validation & 1M-tick parity soak)
- **Authors:** `constdecimalserrno` (`OwO-Workshop`)
- **Hardware / Runtime Verified:** Apple Silicon (`aarch64-macos`), `x86_64-linux` (CI), zero-import `wasm32-unknown-unknown` (`wasmtime` / `node`)
- **Reproducible Harness:** `scripts/run-phys06-soak.py --bench --soak --ticks 1000000`
- **Code Anchor:** `crates/owo-engine-sim/src/substep.rs` (`LOCKED_SUBSTEP_RATE`, `FIXED_DT`, `FIXED_DT_HZ`, `TimestepConfig`)

## Context

`owo-engine-sim` executes deterministic zero-float, zero-`i128` `I16F16` / `I48F16` / `I2F30` physics (`PHYS-04` single-rigid-body chassis + `PHYS-05` 4-wheel SxS swept-sphere suspension, Pacejka-lite biome LUT, and selectable `2WD / 4WD / DiffLock` drivetrain). Native Apple Silicon editor/host presentation runs at `120 Hz` Metal (`ADR-0001`), while shipped games target `wasm32-unknown-unknown` WebGPU/WebGL2 at `60+ Hz` and `CORE-06` golden `.tape` replays default to `60 Hz` (`CORE_PARITY_TICK_RATE_HZ = 60`).

`PHYS-06` requires empirically comparing `60 Hz` (`1` sub-step per `60 Hz` frame, `FIXED_DT_60HZ = Fixed::from_bits(1_092)`) against `120 Hz` (`2` sub-steps per `60 Hz` frame, `FIXED_DT_120HZ = Fixed::from_bits(546)`) on SxS suspension stability and `wasm32` frame budget, locking `FIXED_DT`, and gating a `1,000,000`-tick cross-target parity soak across `aarch64-macos`, `x86_64-linux`, and `wasm32`.

## Empirical Findings

### 1. SxS Suspension Stability (`60 Hz` vs. `120 Hz`)

Measured by `python3 scripts/run-phys06-soak.py --bench` across three matched-duration scenarios (`180` frames drop-test from `y = 3.0 m`, `300` frames `DiffLock` staggered rock-crawl, `240` frames `4WD` wood-ramp jump-landing):

| Metric | `60 Hz` (`1` sub-step/frame) | `120 Hz` (`2` sub-steps/frame) | Delta |
|---|---|---|---|
| **Drop peak compression** | `0.4686 m` (`30,708` raw bits) | `0.4411 m` (`28,906` raw bits) | `-5.9%` |
| **Drop bump-stop frames** | `0` | `0` | Equal |
| **Drop peak rebound height** | `1.1677 m` (`76,526` raw bits) | `1.1682 m` (`76,558` raw bits) | `+0.04%` (virtually identical) |
| **Drop settle frame** | `53` (`0.883 s`) | `54` (`0.900 s`) | `60 Hz` settles 1 frame faster |
| **Rock-crawl `+Z` progress** | `36.64 m` (`2,401,048` raw bits) | `35.67 m` (`2,337,603` raw bits) | `-2.6%` |
| **Rock-crawl force-clamp frames** | `0` | `0` | Equal |
| **Rock-crawl min `up.y` (`I2F30`)** | `0.9872` (`1,059,992,607`) | `0.9877` (`1,060,574,425`) | `+0.05%` |
| **Jump peak height** | `3.465 m` (`227,074` raw bits) | `3.449 m` (`226,061` raw bits) | `-0.4%` |
| **Jump airborne frames** | `11` | `10` | `-1` frame |
| **Jump peak landing compression** | `0.5600 m` (`36,700` raw bits) | `0.5600 m` (`36,700` raw bits) | Equal (clean bump-stop clamp) |
| **Invariant violations / saturation faults** | **`0` / `0`** | **`0` / `0`** | Both clean |

### 2. `wasm32` Frame Budget (`3,600` 60 Hz frames, zero-import `wasm32-unknown-unknown` `--release`)

| Profile | Total (`3,600` frames) | Per `60 Hz` Frame | Share of `16.67 ms` Budget |
|---|---|---|---|
| **`60 Hz`** (`1` sub-step/frame) | `116.19 ms` | **`0.0323 ms`** | **`0.19%`** |
| **`120 Hz`** (`2` sub-steps/frame) | `241.30 ms` | `0.0670 ms` | `0.40%` (`2.07×` CPU cost) |

### 3. 1,000,000-Tick Mixed-Terrain Cross-Target Parity Soak (`60 Hz` Locked Profile)

Autonomous deterministic ChaCha8 fuzzer applying extreme steering (`±1.0`), full throttle/reverse (`±1.0`), service brake, handbrake, and `2WD / 4WD / DiffLock` switching across a 7-biome walled arena (`Ground`, `Rock`, `Wood`, `Sand`, `Snow`, `Mud`, `Ice`):

- **Ticks executed:** `1,000,000` (`3,746,355` grounded wheel-ticks = `93.7%` active tire contact)
- **Saturation faults:** `0`
- **Invariant violations:** `0`
- **Bit-exact `state_hash`:** `067c1df2d63e77040298bb5a5b64f1942da378b4ffb83fe91bcbd71fe79f2f38`
- **Bit-exact `chain_hash`:** `66705ff7ce722a072a2f5b8736b7d960c803bc6f6bddf8ab09604194f3c2d88d`
- **Verified targets:** `aarch64-macos`, zero-import `wasm32-unknown-unknown` (`0` WASM imports, `125,976` bytes), and `x86_64-linux` + `wasmtime` gated in `.github/workflows/ci.yml`.

## Decision

1. **Lock `FIXED_DT` at `60 Hz` (`LOCKED_SUBSTEP_RATE = SubstepRate::Hz60`, `FIXED_DT_HZ = 60`, `FIXED_DT = Fixed::from_bits(1_092)`, `16_667 us` per tick).**
   - `60 Hz` preserves full `I16F16` dynamic range on per-tick² force/torque/gravity terms (avoiding the `1/4` bit-precision shrink required by `120 Hz`), settles equally fast with virtually identical rebound (`+0.04%`), uses half the WASM CPU (`0.19%` vs. `0.40%` of the `16.67 ms` budget), and keeps 10-minute `.tape` replays at `36,000` ticks within the `15–50 KB` size budget.
   - Native `120 Hz` Metal presentation (`ADR-0001`) renders smoothly via read-only visual interpolation over the locked `60 Hz` deterministic simulation core.
2. **Retain `SubstepRate::Hz120` and `sxs_config_for_rate(SubstepRate::Hz120)`** as an empirically verified optional profile for future high-speed games that opt into `120 Hz` sub-stepping.
3. **Gate the 1,000,000-tick cross-target SxS parity soak in CI** across `aarch64-macos`, `x86_64-linux`, and `wasm32` (`wasmtime`) with zero hash divergence and zero saturation/invariant faults.

## Consequences

- `crates/owo-engine-sim` exports `LOCKED_SUBSTEP_RATE`, `FIXED_DT_HZ`, `FIXED_DT`, `SubstepRate`, and `TimestepConfig` as the single source of truth for host and `wasm32` fixed-timestep loops.
- Existing `PHYS-05` `SxsConfig::default()` and `CORE-06` `60 Hz` golden `.tape` fixtures remain 100% compatible with zero breaking changes.
- Any future change to `LOCKED_SUBSTEP_RATE` or SxS physics integrators must pass the 3-way 1M-tick parity soak in CI.
