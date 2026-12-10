#!/usr/bin/env bash
# Build games/sxs-sandbox/ static web dist/ and serve it strictly on 127.0.0.1
# with proper application/wasm MIME type and COOP/COEP headers.
set -euo pipefail
export LC_ALL=C

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)"
REPO_ROOT="$(cd -- "${SCRIPT_DIR}/.." && pwd -P)"
DEFAULT_BASE="${TMPDIR:-${REPO_ROOT}/games/sxs-sandbox/target}"
OUT_DIR="${1:-${OWO_SXS_DIST_DIR:-${DEFAULT_BASE%/}/owo-engine/sxs-dist}}"
PORT="${PORT:-8787}"

if [[ ! "$PORT" =~ ^[0-9]+$ ]] || (( PORT < 1024 || PORT > 65535 )); then
  printf 'play-sxs.sh: error: PORT must be an integer in 1024..65535 (got %s)\n' "$PORT" >&2
  exit 2
fi

"${SCRIPT_DIR}/build-sxs-web-dist.sh" "$OUT_DIR"

cat <<EOF

========================================================================
  OwO Engine — SxS 4-Biome Sandbox (Local Web Server)
  URL:       http://127.0.0.1:${PORT}/
  Dist dir:  ${OUT_DIR}

  Controls:
    WASD / Arrow keys  Steer, throttle, brake / reverse
    Space              Handbrake
    1 / 2              Rock Crawler / Dune Runner Rhai presets
    B                  Toggle autonomous driver_bot.rhai
    M                  Cycle mode (FreeRoam / Checkpoint / Jump / RockCrawl)
    R                  Reset vehicle & camera
    T                  Copy shareable #tape= ghost URL
    Gamepad            Left stick steer, RT gas, LT brake, A/B handbrake
    Agent Handle       window.__owoSxs (observe / act / rewind / evalRhai)
========================================================================

EOF

exec python3 - "$OUT_DIR" "$PORT" <<'PY'
import http.server
import socketserver
import sys

dist_dir = sys.argv[1]
port = int(sys.argv[2])

class SxsHandler(http.server.SimpleHTTPRequestHandler):
    extensions_map = {
        **http.server.SimpleHTTPRequestHandler.extensions_map,
        ".wasm": "application/wasm",
        ".js": "text/javascript; charset=utf-8",
        ".mjs": "text/javascript; charset=utf-8",
        ".lpak": "application/octet-stream",
        ".json": "application/json; charset=utf-8",
        ".html": "text/html; charset=utf-8",
    }

    def __init__(self, *args, **kwargs):
        super().__init__(*args, directory=dist_dir, **kwargs)

    def end_headers(self):
        self.send_header("Cross-Origin-Opener-Policy", "same-origin")
        self.send_header("Cross-Origin-Embedder-Policy", "require-corp")
        self.send_header("Cache-Control", "no-store")
        super().end_headers()

socketserver.TCPServer.allow_reuse_address = True
with socketserver.TCPServer(("127.0.0.1", port), SxsHandler) as httpd:
    try:
        httpd.serve_forever()
    except KeyboardInterrupt:
        pass
PY
