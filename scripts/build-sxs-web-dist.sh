#!/usr/bin/env bash
# Build and validate the static web-only dual-WASM bundle for games/sxs-sandbox/:
#   dist/index.html, dist/loader.js (minimal boot shim only),
#   dist/game_webgpu.wasm, dist/game_webgl.wasm,
#   dist/core.lpak, dist/chunk_<blake3>.lpak (4 biomes), dist/bundle-manifest.json.
set -euo pipefail
export LC_ALL=C

if [[ -n "${HOME:-}" && -x "${HOME}/.cargo/bin/cargo" ]]; then
  PATH="${HOME}/.cargo/bin:${PATH}"
  export PATH
fi

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)"
REPO_ROOT="$(cd -- "${SCRIPT_DIR}/.." && pwd -P)"
GAME_WS="${REPO_ROOT}/games/sxs-sandbox"

OUT_DIR="${1:-}"
if [[ -z "$OUT_DIR" ]]; then
  printf 'Usage: %s <out_dir>\n' "$0" >&2
  exit 2
fi
if [[ "$OUT_DIR" != /* ]]; then
  OUT_DIR="${PWD}/${OUT_DIR}"
fi

BASE_TARGET="${CARGO_TARGET_DIR:-${GAME_WS}/target}"
WEBGPU_TARGET="${BASE_TARGET}/webgpu"
WEBGL_TARGET="${BASE_TARGET}/webgl"
HOST_TARGET="${BASE_TARGET}/host"

# 1. Build primary WebGPU WASM module (no webgl feature).
(
  cd -- "$GAME_WS"
  CARGO_TARGET_DIR="$WEBGPU_TARGET" cargo build --locked --release \
    --target wasm32-unknown-unknown -p sxs-presentation --lib
)
WEBGPU_WASM="${WEBGPU_TARGET}/wasm32-unknown-unknown/release/sxs_presentation.wasm"

# 2. Build fallback WebGL2 WASM module (--features webgl).
(
  cd -- "$GAME_WS"
  CARGO_TARGET_DIR="$WEBGL_TARGET" cargo build --locked --release \
    --target wasm32-unknown-unknown -p sxs-presentation --lib --features webgl
)
WEBGL_WASM="${WEBGL_TARGET}/wasm32-unknown-unknown/release/sxs_presentation.wasm"

# 3. Assemble and fail-closed validate static web-only dist/ (minimal JS shim + .lpak chunks).
(
  cd -- "$GAME_WS"
  CARGO_TARGET_DIR="$HOST_TARGET" cargo run --locked -p sxs-presentation --bin sxs_web_dist -- \
    "$OUT_DIR" "$WEBGPU_WASM" "$WEBGL_WASM"
)
