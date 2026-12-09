# OwO Engine (`OwO-Workshop/owo-engine`) — Agent Rules

Part of **The OwO Line** (`OwO-Workshop`). The master charter, policies, product design doc, schemas, themes, and UI kit synced into `.owo-spec/` (`CHARTER.md`, `policies/security.md`, `policies/apple-silicon-performance.md`, `products/owo-engine.md`, `schemas/v1/component-manifest.schema.json`, `themes/`, `ui-kit/`) are binding — never hand-edit `.owo-spec/`.

## Non-Negotiable Core Pillars

1. **100% Free & Open Source Forever (`Apache-2.0`, No-CLA):** Zero telemetry, zero cloud accounts, zero phone-home.
2. **Zero-Float, Zero-`i128` Determinism:** Simulation, physics, and Rhai (`no_float`) scripts ban `f32`/`f64`, `i128`/`u128`, `HashMap`/`HashSet`, `SystemTime`/`Instant`, and `thread_rng`.
3. **Security-Focused to a Fault (Fail Closed):**
   - **Zone B1 Zero-Network Host Daemon:** `libexec/owo-engined` carries zero outbound network entitlements; local `0600` `AF_UNIX` `control.sock` (`getpeereid()` + `LOCAL_PEERTOKEN`) only.
   - **Argv-Only Subprocesses & Path Guards:** Zero `sh -c` / `eval`; reject `..` path traversal, NUL bytes, and symlink escapes.
   - **Editor Viewport (`ADR-0001`):** Path B (`OwO Mux` Docked 120 Hz Metal Stage via `watch-stage`) keeps `owo ui engine` chrome on unmodified `OWO_UI_STRICT_CSP`.
   - **Pillar 5 MCP Governance:** `services.engine` defaults to `read-only`; `baseline_update`, `build_publish_wasm`, and `config_write` always require `prompt-user` Micro-Approval Cards.
   - **`ADR-0002` Privacy Gate:** Strictly `constdecimalserrno` / `OwO-Workshop` identity; zero absolute local paths, CGNAT IPs, or secret prefixes in tracked files.
4. **Apple Silicon Host + Web-Only Game Export:** Host daemon and native Metal CI target `aarch64-apple-darwin`; shipped games target `wasm32-unknown-unknown` (WebGPU/WASM + WebGL2 fallback) exclusively.

## Verification Commands

- `./scripts/sync-spec.sh --check`
- `python3 scripts/verify-boot-01.py --tier all`

## Ticket runbook

- **Deploy method:** no deploy
- **Merge deploys:** no
- **Autonomous deploy:** no
- **Deploy window/freeze:** none
- **Shared/critical-path code:** `crates/owo-engine-math`, `crates/owo-engine-sim`, `share/owo/components/engine.json`
- **Merge level:** Free rein (`OwO-Workshop/*`, per `RULE-013`)
- **Confirmed expected outages:** none
- **Step 13 review override:** none
