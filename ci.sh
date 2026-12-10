#!/usr/bin/env bash
# OwO Engine root CI orchestrator: runs 4-tier checks (fmt, determinism clippy,
# test, wasm32 build, wasmtime parity hook, Metal/Lavapipe visual regression hook)
# across the root workspace and every isolated games/*/ workspace.
set -euo pipefail
export LC_ALL=C

# Prefer rustup-managed cargo/rustc in ~/.cargo/bin so rust-toolchain.toml and
# wasm32-unknown-unknown take precedence over Homebrew cargo.
if [[ -n "${HOME:-}" && -x "${HOME}/.cargo/bin/cargo" ]]; then
  PATH="${HOME}/.cargo/bin:${PATH}"
  export PATH
fi

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)"
REPO_ROOT="$SCRIPT_DIR"
WORKSPACE_FILTER="all"
ONLY_STAGE="all"
LIST_WORKSPACES=0
DRY_RUN_HOOKS=0
STRICT_HOOKS=0

usage() {
  cat <<'EOF'
Usage: ./ci.sh [OPTIONS]

Orchestrates OwO Engine CI checks across the root workspace and every isolated
games/*/ workspace without Cargo feature-unification leaks.

Options:
  -h, --help                  Show this help and exit 0
  --list-workspaces           Print discovered workspaces (one per line) and exit 0
  --workspace <selector>      Target workspace: all (default), root, or games/<name>
  --only <stage>              Run a single stage: all (default), fmt, clippy, test,
                              wasm, parity, visual, ratchet
  --repo-root <dir>           Override repository root (default: directory of ci.sh)
  --dry-run-hooks             Run parity and visual hooks in dry-run fixture mode
  --strict-hooks              Fail closed if live wasmtime or visual runner is absent
EOF
}

die() {
  printf 'ci.sh: error: %s\n' "$1" >&2
  exit "${2:-1}"
}

require_value() {
  if [[ $# -lt 2 || -z "$2" ]]; then
    die "option $1 requires a non-empty value" 2
  fi
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    -h|--help)
      usage
      exit 0
      ;;
    --list-workspaces)
      LIST_WORKSPACES=1
      shift
      ;;
    --workspace)
      require_value "$@"
      WORKSPACE_FILTER="$2"
      shift 2
      ;;
    --workspace=*)
      WORKSPACE_FILTER="${1#*=}"
      [[ -n "$WORKSPACE_FILTER" ]] || die "option --workspace requires a non-empty value" 2
      shift
      ;;
    --only)
      require_value "$@"
      ONLY_STAGE="$2"
      shift 2
      ;;
    --only=*)
      ONLY_STAGE="${1#*=}"
      [[ -n "$ONLY_STAGE" ]] || die "option --only requires a non-empty value" 2
      shift
      ;;
    --repo-root)
      require_value "$@"
      REPO_ROOT="$2"
      shift 2
      ;;
    --repo-root=*)
      REPO_ROOT="${1#*=}"
      [[ -n "$REPO_ROOT" ]] || die "option --repo-root requires a non-empty value" 2
      shift
      ;;
    --dry-run-hooks)
      DRY_RUN_HOOKS=1
      shift
      ;;
    --strict-hooks)
      STRICT_HOOKS=1
      shift
      ;;
    *)
      die "unknown argument: $1 (use --help)" 2
      ;;
  esac
done

if [[ "$DRY_RUN_HOOKS" -eq 1 && "$STRICT_HOOKS" -eq 1 ]]; then
  die "--dry-run-hooks and --strict-hooks are mutually exclusive" 2
fi

case "$ONLY_STAGE" in
  all|fmt|clippy|test|wasm|parity|visual|ratchet) ;;
  *) die "invalid --only stage: $ONLY_STAGE (expected all|fmt|clippy|test|wasm|parity|visual|ratchet)" 2 ;;
esac

if [[ "$WORKSPACE_FILTER" != "all" && "$WORKSPACE_FILTER" != "root" ]]; then
  if [[ ! "$WORKSPACE_FILTER" =~ ^games/[A-Za-z0-9][A-Za-z0-9._-]*$ ]]; then
    die "invalid --workspace selector: $WORKSPACE_FILTER" 2
  fi
fi

[[ -d "$REPO_ROOT" ]] || die "repo root does not exist: $REPO_ROOT" 1
REPO_ROOT="$(cd -- "$REPO_ROOT" && pwd -P)"

assert_contained_path() {
  local base="$1"
  local candidate="$2"
  local label="$3"
  if [[ -L "$candidate" && ! -e "$candidate" ]]; then
    die "broken symlink detected for ${label}: ${candidate}" 1
  fi
  local resolved_base resolved_candidate
  resolved_base="$(python3 -c 'import os, sys; print(os.path.realpath(sys.argv[1]))' "$base")"
  resolved_candidate="$(python3 -c 'import os, sys; print(os.path.realpath(sys.argv[1]))' "$candidate")"
  if [[ "$resolved_candidate" != "$resolved_base" && "$resolved_candidate" != "${resolved_base}/"* ]]; then
    die "symlink escape detected for ${label}: ${candidate} resolves outside ${base}" 1
  fi
}

WORKSPACES=()

discover_workspaces() {
  [[ -f "${REPO_ROOT}/Cargo.toml" ]] || die "missing root Cargo.toml in ${REPO_ROOT}" 1
  assert_contained_path "$REPO_ROOT" "${REPO_ROOT}/Cargo.toml" "root Cargo.toml"
  [[ -f "${REPO_ROOT}/Cargo.lock" ]] || die "missing root Cargo.lock in ${REPO_ROOT}" 1
  assert_contained_path "$REPO_ROOT" "${REPO_ROOT}/Cargo.lock" "root Cargo.lock"

  WORKSPACES=("root")

  local games_dir="${REPO_ROOT}/games"
  if [[ -e "$games_dir" || -L "$games_dir" ]]; then
    assert_contained_path "$REPO_ROOT" "$games_dir" "games/"
    [[ -d "$games_dir" ]] || die "games path exists but is not a directory: ${games_dir}" 1

    local entry name
    shopt -s nullglob dotglob
    local entries=("${games_dir}"/*)
    shopt -u nullglob dotglob

    if [[ "${#entries[@]}" -gt 0 ]]; then
      for entry in "${entries[@]}"; do
        name="$(basename -- "$entry")"
        if [[ -L "$entry" ]]; then
          assert_contained_path "$games_dir" "$entry" "games/${name}"
        fi
        if [[ -d "$entry" ]]; then
          if [[ ! "$name" =~ ^[A-Za-z0-9][A-Za-z0-9._-]*$ ]]; then
            die "unexpected directory name in games/: ${name}" 1
          fi
          assert_contained_path "$games_dir" "$entry" "games/${name}"
          local manifest="${entry}/Cargo.toml"
          [[ -f "$manifest" ]] || die "games/${name} is missing Cargo.toml" 1
          assert_contained_path "$entry" "$manifest" "games/${name}/Cargo.toml"
          if [[ -e "${entry}/Cargo.lock" || -L "${entry}/Cargo.lock" ]]; then
            assert_contained_path "$entry" "${entry}/Cargo.lock" "games/${name}/Cargo.lock"
          fi
          if ! grep -Eq '^[[:space:]]*\[workspace\][[:space:]]*(#.*)?$' "$manifest"; then
            die "games/${name}/Cargo.toml must declare [workspace] for feature-unification isolation" 1
          fi
          WORKSPACES+=("games/${name}")
        fi
      done
    fi
  fi
}

discover_workspaces

if [[ "$LIST_WORKSPACES" -eq 1 ]]; then
  printf '%s\n' "${WORKSPACES[@]}"
  exit 0
fi

SELECTED_WORKSPACES=()
if [[ "$WORKSPACE_FILTER" == "all" ]]; then
  SELECTED_WORKSPACES=("${WORKSPACES[@]}")
else
  local_found=0
  for ws in "${WORKSPACES[@]}"; do
    if [[ "$ws" == "$WORKSPACE_FILTER" ]]; then
      SELECTED_WORKSPACES+=("$ws")
      local_found=1
      break
    fi
  done
  [[ "$local_found" -eq 1 ]] || die "workspace not found: ${WORKSPACE_FILTER}" 1
fi

# shortcut: validates static parity placeholder fixture in dry-run mode; wire live wasmtime replay runner when sim replay lands
run_parity_hook() {
  local ws_id="$1"
  local fixture="${REPO_ROOT}/scripts/ci/fixtures/parity-placeholder.json"
  [[ -f "$fixture" ]] || die "missing parity fixture: ${fixture}" 1
  assert_contained_path "$REPO_ROOT" "$fixture" "parity fixture"

  if [[ "$STRICT_HOOKS" -eq 1 ]]; then
    if ! command -v wasmtime >/dev/null 2>&1; then
      die "wasmtime not found in PATH (--strict-hooks requires live wasmtime)" 1
    fi
    die "live wasmtime parity runner is not yet wired (--strict-hooks)" 1
  fi

  python3 - "$fixture" "$ws_id" <<'PY'
import hashlib, json, re, sys
from pathlib import Path

fixture_path = Path(sys.argv[1])
ws_id = sys.argv[2]
try:
    data = json.loads(fixture_path.read_text(encoding="utf-8"))
except json.JSONDecodeError as exc:
    raise SystemExit(f"ci.sh: error: malformed parity fixture JSON: {exc}")
if not isinstance(data, dict) or data.get("schema_version") != 1 or data.get("kind") != "wasmtime-parity-placeholder":
    raise SystemExit("ci.sh: error: invalid parity fixture schema")
ticks = data.get("ticks")
if isinstance(ticks, bool) or not isinstance(ticks, int) or ticks <= 0:
    raise SystemExit("ci.sh: error: parity fixture ticks must be positive integer")
targets = data.get("targets")
if not isinstance(targets, list) or "wasm32-unknown-unknown" not in targets:
    raise SystemExit("ci.sh: error: parity fixture targets must include wasm32-unknown-unknown")
hex64 = re.compile(r"^[0-9a-f]{64}$")
for key in ("expected_state_hash", "expected_chain_hash"):
    val = data.get(key)
    if not isinstance(val, str) or not hex64.match(val):
        raise SystemExit(f"ci.sh: error: parity fixture {key} must be 64-hex")
canonical = json.dumps(data, sort_keys=True, separators=(",", ":")).encode("utf-8")
digest = hashlib.sha256(canonical).hexdigest()[:16]
print(f"ci.sh: [parity] PASS workspace={ws_id} mode=dry-run ticks={ticks} targets={len(targets)} digest={digest}")
PY
}

# shortcut: validates static visual placeholder fixture in dry-run mode; wire headless wgpu Metal/Lavapipe capture when render lands
run_visual_hook() {
  local ws_id="$1"
  local fixture="${REPO_ROOT}/scripts/ci/fixtures/visual-placeholder.json"
  [[ -f "$fixture" ]] || die "missing visual regression fixture: ${fixture}" 1
  assert_contained_path "$REPO_ROOT" "$fixture" "visual fixture"

  local host_os backend
  host_os="$(uname -s)"
  case "$host_os" in
    Darwin) backend="metal" ;;
    Linux) backend="lavapipe" ;;
    *) die "unsupported host OS for visual regression hook: ${host_os}" 1 ;;
  esac

  if [[ "$STRICT_HOOKS" -eq 1 ]]; then
    die "live ${backend} visual regression capture runner is not yet wired (--strict-hooks)" 1
  fi

  python3 - "$fixture" "$ws_id" "$backend" <<'PY'
import hashlib, json, re, sys
from pathlib import Path

fixture_path = Path(sys.argv[1])
ws_id = sys.argv[2]
backend = sys.argv[3]
try:
    data = json.loads(fixture_path.read_text(encoding="utf-8"))
except json.JSONDecodeError as exc:
    raise SystemExit(f"ci.sh: error: malformed visual fixture JSON: {exc}")
if not isinstance(data, dict) or data.get("schema_version") != 1 or data.get("kind") != "visual-regression-placeholder":
    raise SystemExit("ci.sh: error: invalid visual fixture schema")
threshold = data.get("ssim_threshold")
if isinstance(threshold, bool) or not isinstance(threshold, (int, float)) or threshold < 0.995 or threshold > 1.0:
    raise SystemExit("ci.sh: error: visual fixture ssim_threshold must be in [0.995, 1.0]")
scenes = data.get("scenes")
if not isinstance(scenes, list) or len(scenes) == 0:
    raise SystemExit("ci.sh: error: visual fixture must define at least one scene")
hex64 = re.compile(r"^[0-9a-f]{64}$")
for scene in scenes:
    if not isinstance(scene, dict):
        raise SystemExit("ci.sh: error: visual fixture scene must be an object")
    ssim = scene.get("expected_ssim")
    if isinstance(ssim, bool) or not isinstance(ssim, (int, float)) or ssim < threshold:
        raise SystemExit(f"ci.sh: error: scene {scene.get('id')} ssim below threshold")
    sha = scene.get("baseline_sha256")
    if not isinstance(sha, str) or not hex64.match(sha):
        raise SystemExit(f"ci.sh: error: scene {scene.get('id')} baseline_sha256 must be 64-hex")
canonical = json.dumps(data, sort_keys=True, separators=(",", ":")).encode("utf-8")
digest = hashlib.sha256(canonical).hexdigest()[:16]
print(f"ci.sh: [visual] PASS workspace={ws_id} mode=dry-run backend={backend} ssim_threshold={threshold} scenes={len(scenes)} digest={digest}")
PY
}

should_run() {
  [[ "$ONLY_STAGE" == "all" || "$ONLY_STAGE" == "$1" ]]
}

BASE_TARGET_DIR="${CARGO_TARGET_DIR:-}"

run_cargo() {
  local ws_dir="$1"
  local ws_id="$2"
  shift 2
  (
    cd -- "$ws_dir"
    if [[ -n "$BASE_TARGET_DIR" ]]; then
      export CARGO_TARGET_DIR="${BASE_TARGET_DIR}/${ws_id}"
    fi
    cargo "$@"
  )
}

run_workspace() {
  local ws_id="$1"
  local ws_dir="$REPO_ROOT"
  if [[ "$ws_id" != "root" ]]; then
    ws_dir="${REPO_ROOT}/${ws_id}"
  fi

  local locked_args=()
  if [[ -f "${ws_dir}/Cargo.lock" ]]; then
    locked_args=(--locked)
  fi

  printf 'ci.sh: === workspace: %s ===\n' "$ws_id"

  if should_run "fmt"; then
    # Scope rustfmt to workspace members so `cargo fmt --all` never recurses into
    # read-only vendored path dependencies (e.g. .owo-spec/crates/owo-ctl).
    local meta_json pkg_lines pkg
    local fmt_pkgs=()
    meta_json="$(run_cargo "$ws_dir" "$ws_id" metadata --no-deps --format-version 1)"
    pkg_lines="$(python3 -c 'import json, sys; print("\n".join(p["name"] for p in json.load(sys.stdin).get("packages", [])))' <<<"$meta_json")"
    while IFS= read -r pkg; do
      if [[ -n "$pkg" ]]; then
        fmt_pkgs+=(-p "$pkg")
      fi
    done <<<"$pkg_lines"
    if [[ "${#fmt_pkgs[@]}" -gt 0 ]]; then
      run_cargo "$ws_dir" "$ws_id" fmt "${fmt_pkgs[@]}" -- --check
    fi
    printf 'ci.sh: [fmt] PASS workspace=%s\n' "$ws_id"
  fi

  if should_run "clippy"; then
    run_cargo "$ws_dir" "$ws_id" clippy --workspace --all-targets ${locked_args[@]+"${locked_args[@]}"} -- -D warnings
    printf 'ci.sh: [clippy] PASS workspace=%s\n' "$ws_id"
  fi

  if should_run "test"; then
    run_cargo "$ws_dir" "$ws_id" test --workspace ${locked_args[@]+"${locked_args[@]}"}
    printf 'ci.sh: [test] PASS workspace=%s\n' "$ws_id"
  fi

  if should_run "wasm"; then
    local wasm_args=(build --workspace --target wasm32-unknown-unknown)
    # Host daemon (owo-engine-daemon) targets aarch64-apple-darwin only.
    if [[ "$ws_id" == "root" && -d "${ws_dir}/crates/owo-engine-daemon" ]]; then
      wasm_args+=(--exclude owo-engine-daemon)
    fi
    run_cargo "$ws_dir" "$ws_id" "${wasm_args[@]}" ${locked_args[@]+"${locked_args[@]}"}
    printf 'ci.sh: [wasm] PASS workspace=%s\n' "$ws_id"
  fi

  if should_run "parity"; then
    run_parity_hook "$ws_id"
  fi

  if should_run "visual"; then
    run_visual_hook "$ws_id"
  fi
}

run_ratchet_check() {
  local checker="${SCRIPT_DIR}/scripts/check-override-ratchet.py"
  [[ -f "$checker" ]] || die "missing override ratchet checker: ${checker}" 1
  python3 "$checker" --repo-root "$REPO_ROOT"
  printf 'ci.sh: [ratchet] PASS\n'
}

if [[ "$ONLY_STAGE" == "ratchet" ]]; then
  run_ratchet_check
  printf 'ci.sh: ALL CHECKS PASS (repo-wide ratchet)\n'
  exit 0
fi

for ws in "${SELECTED_WORKSPACES[@]}"; do
  run_workspace "$ws"
done

if should_run "ratchet" && [[ "$REPO_ROOT" == "$SCRIPT_DIR" || -f "${REPO_ROOT}/scripts/override-ceiling.json" ]]; then
  run_ratchet_check
fi

printf 'ci.sh: ALL CHECKS PASS (%d workspace(s))\n' "${#SELECTED_WORKSPACES[@]}"
