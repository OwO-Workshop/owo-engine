# OwO Engine

**OwO Engine** (`OwO-Workshop/owo-engine`) is a standalone, local-first, all-Rust low-poly 3D game engine and authoring editor in **The OwO Line**.

It pairs a zero-float, zero-`i128` fixed-point simulation core, bake-time enforced PS1/N64 "limit the canvas" budgets, Rhai (`no_float`) scriptability, Trackmania-model seeded determinism, progressive WebGPU/WASM web streaming, and the OwO 3-Surface Contract (`owo engine <action>`, `owo mcp --service engine`, `owo ui engine`).

## Core Engine Quirks

1. **All-Rust, PS1/N64 Low-Poly, Pure Fixed-Point & Ints:** Zero floating-point (`f32`/`f64`) and zero `i128`/`u128` in simulation, physics, or gameplay scripts (`#![deny(clippy::float_arithmetic)]`).
2. **Everything Is Scriptable:** Gameplay rules, procedural world/mesh/palette generators, editor brushes, camera rigs, HUD bindings, audio patches, and AI test bots script through one deterministic command and Rhai (`no_float`) API.
3. **100% Deterministic with Seeds (Trackmania Model):** Every run is a pure function of `(world_seed, map_hash, input_tape)` — bit-identical across `aarch64-macos`, `x86_64-linux`, and shipped `wasm32`.
4. **Progressive Web Asset Streaming:** Shipped games target the web (`wasm32-unknown-unknown` WebGPU/WASM + WebGL2 fallback), booting in `< 1 s` from `core.lpak` + `SIM` while streaming `chunk_<blake3>.lpak` `RENDER` and audio packs asynchronously.
5. **4-Tier Verification (`RULE-030`):** Enforces Unit, Integration, Sim (cross-target replay & headless visual SSIM), and Agent Fuzzing across every layer.

## Architecture & Docs

- Canonical product design doc: [`.owo-spec/products/owo-engine.md`](.owo-spec/products/owo-engine.md)
- Ecosystem charter & security policy: [`.owo-spec/CHARTER.md`](.owo-spec/CHARTER.md), [`.owo-spec/policies/security.md`](.owo-spec/policies/security.md)
- Editor viewport ADR (Path B — `OwO Mux` Docked 120 Hz Metal Stage): [`docs/adr/0001-editor-viewport-path.md`](docs/adr/0001-editor-viewport-path.md)
- Drop-in component manifest: [`share/owo/components/engine.json`](share/owo/components/engine.json)

## Spec Sync & Verification

`.owo-spec/` is a read-only mirror of `OwO-Workshop/owo-spec` — never edit files inside `.owo-spec/` by hand.

```bash
# Verify .owo-spec/ matches OwO-Workshop/owo-spec (pass --spec-dir if not a sibling checkout)
./scripts/sync-spec.sh --check

# Run BOOT-01 4-tier governance, manifest, spec-sync, and fuzz verification
python3 scripts/verify-boot-01.py --tier all
```

## License, Contributing, Security & Trademarks

- Licensed under the **Apache License 2.0** ([`LICENSE`](LICENSE)).
- Contributions follow **Inbound = Outbound** with no CLA ([`CONTRIBUTING.md`](CONTRIBUTING.md)).
- Report security issues privately via GitHub Security Advisories ([`SECURITY.md`](SECURITY.md)).
- Product names and marks are governed by [`TRADEMARK.md`](TRADEMARK.md) (retiring `owo-gaming` in favor of **OwO Engine**).
