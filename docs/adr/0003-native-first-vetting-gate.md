# Repo ADR-0003: Native-First Vetting Gate & Override Ratchet

> Repo-local ADR (`docs/adr/0003`).

- **Status:** Accepted
- **Date:** 2026-12-10
- **Ticket:** `#102` (Debloat Wave 0 — Native-First Vetting Gate & Override Ratchet)
- **Authors:** `constdecimalserrno` (`OwO-Workshop`)
- **Enforcement Harness:** `python3 scripts/check-override-ratchet.py` (wired into `./ci.sh --only ratchet` and `.github/workflows/ci.yml`)
- **Ceiling Manifest:** `scripts/override-ceiling.json`

## Context

`owo-engine` enforces strict determinism, security-focused fail-closed boundaries, and Apple Silicon / `wasm32-unknown-unknown` discipline across its Rust workspace crates, isolated `games/*/` workspaces, and web/editor shims. Rapid feature delivery accumulated four classes of structural debt:

1. **Duplicate hand-rolled primitives:** `crates/owo-engine-daemon/src/limits.rs` embeds a hand-rolled 4-lane FNV-1a digest (`0xcbf2_9ce4_8422_2325`) even though `blake3` is already a workspace dependency.
2. **Oversized daemon modules:** `crates/owo-engine-daemon/src/abilities.rs` (`2,571` LOC), `parity_ops.rs` (`2,034` LOC), `engine_ops.rs` (`1,964` LOC), and `control.rs` (`1,180` LOC) exceed healthy module boundaries, making security and determinism review harder.
3. **Silent error drops (`RULE-025`) and catch-all WASM stubs:** Ten audited sites across `control.rs`, `play.rs`, `streamer.rs`, `sandbox.rs`, and `crates/owo-engine-web/web/loader.js` either discard fallible `Result` values (`let _ = ...`, silent `is_err()` / `Err(_)` drops) or mask unknown WASM imports behind a catch-all `new Proxy` stub.
4. **Thick JS editor core:** `share/owo/ui/engine/editor-core.js` (`1,714` LOC) duplicates IR/editor state management instead of remaining a thin daemon-backed observer over `owo-engine-editor-ir`.

Without an automated gate, cleanup work can regress in subsequent PRs.

## Decision

Adopt a **Native-First Vetting Gate & Override Ratchet** enforced in local CI (`./ci.sh`) and GitHub Actions (`.github/workflows/ci.yml`):

1. **Native-First Crate Reuse:**
   - Prefer existing workspace crates (`blake3`, `schemars`, `owo-engine-editor-ir`) over hand-rolled hashers, schema serializers, or duplicate IR logic.
   - New hand-rolled cryptographic/digest primitives in `crates/*/src/` or `games/*/src/` are prohibited (`max_hand_rolled_hashers` ratchets from `1` to `0`).
2. **Modular Rust Daemon Sources:**
   - Keep `crates/owo-engine-daemon/src/**/*.rs` modules cohesive, targeting `<= 1,100` LOC per file.
   - Track the maximum file LOC via `max_daemon_rs_file_loc` in `scripts/override-ceiling.json`.
3. **Zero Silent Drops (`RULE-025`) & Explicit WASM Import Allowlist:**
   - Fallible operations must propagate with context or log and recover deliberately; discarded `Result`s (`let _ = ...` on fallible calls, silent `is_err()` / `Err(_) => { continue; }` drops) are forbidden.
   - `crates/owo-engine-web/web/loader.js` must use an explicit WASM import allowlist rather than a catch-all `new Proxy` stub.
   - Track all audited silent drop sites via `max_silent_drops` in `scripts/override-ceiling.json` (ratcheting from `10` to `0`).
4. **Thin Daemon-Backed Editor Observer:**
   - Keep `share/owo/ui/engine/editor-core.js` thin as a read/render observer backed by `owo-engined` and `owo-engine-editor-ir`, rather than duplicating IR transforms in JavaScript.
   - Track its size via `max_editor_core_js_loc` in `scripts/override-ceiling.json`.
5. **Ratchet-Only-Down Policy:**
   - PRs may lower ceilings in `scripts/override-ceiling.json` as debt is retired (the linter emits `ratchet-down hint:` lines whenever `actual < ceiling`).
   - Raising any ceiling in `scripts/override-ceiling.json` is forbidden without an explicit ADR amendment approved alongside the PR.

## Baseline & Ratchet Plan

| Ceiling Key | Wave 0 Baseline | Target | Planned Wave |
|---|---:|---:|---|
| `max_daemon_rs_file_loc` | `2571` (`abilities.rs`) | `<= 1100` | Wave 1 |
| `max_hand_rolled_hashers` | `1` (`limits.rs`) | `0` | Wave 1 |
| `max_silent_drops` | `10` (5 audited files) | `0` | Wave 2 |
| `max_editor_core_js_loc` | `1714` (`editor-core.js`) | Ratchet down | Wave 3 |

## Consequences

- `scripts/check-override-ratchet.py` runs in `./ci.sh` (and `./ci.sh --only ratchet`) and in `.github/workflows/ci.yml` (including `--self-test`).
- Any PR that introduces a new hand-rolled FNV-1a hasher, grows the largest daemon `.rs` file or `editor-core.js` past its pinned ceiling, or adds a tracked silent drop fails CI immediately.
- Waves 1–3 lower each ceiling in `scripts/override-ceiling.json` in the same PR that removes the underlying debt, locking in the improvement permanently.
