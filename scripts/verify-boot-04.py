#!/usr/bin/env python3
"""4-Tier verification suite (RULE-030) for BOOT-04 (root ci.sh):
- Tier 1 (Unit): Argument parsing, exit-code propagation, and workspace discovery across root & games/*/.
- Tier 2 (Integration): ./ci.sh exits 0 locally (including with CARGO_TARGET_DIR unset and empty games/)
  and fails non-zero on injected fmt, determinism clippy, or test failures without leaking Cargo
  workspace feature unification.
- Tier 3 (Sim): Dry-run wasmtime parity hook and Metal/Lavapipe visual regression hook execute
  deterministically against placeholder fixtures (and fail closed on --strict-hooks / bad fixtures).
- Tier 4 (Agent Fuzzing): Adversarial workspace layouts (broken game crate, missing Cargo.toml,
  non-isolated game workspace, dirty Cargo.lock, dir/file/broken symlink escapes, unexpected paths)
  fail fast with clear diagnostics.
"""

from __future__ import annotations

import argparse
import json
import os
import platform
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from typing import Any, Callable


REPO_ROOT = Path(__file__).resolve().parent.parent
CI_SCRIPT = REPO_ROOT / "ci.sh"


def _base_env(target_dir: Path | None = None, *, unset_target_dir: bool = False) -> dict[str, str]:
    env = os.environ.copy()
    cargo_bin = str(Path.home() / ".cargo" / "bin")
    if Path(cargo_bin).is_dir():
        env["PATH"] = f"{cargo_bin}:{env.get('PATH', '')}"
    if unset_target_dir:
        env.pop("CARGO_TARGET_DIR", None)
    elif target_dir is not None:
        env["CARGO_TARGET_DIR"] = str(target_dir)
    return env


def _run_ci(
    args: list[str],
    *,
    cwd: Path | None = None,
    target_dir: Path | None = None,
    unset_target_dir: bool = False,
    timeout: int = 120,
) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [str(CI_SCRIPT), *args],
        cwd=str(cwd or REPO_ROOT),
        env=_base_env(target_dir, unset_target_dir=unset_target_dir),
        text=True,
        capture_output=True,
        timeout=timeout,
    )


def _copy_fixtures(dest_repo: Path) -> None:
    src = REPO_ROOT / "scripts" / "ci" / "fixtures"
    dst = dest_repo / "scripts" / "ci" / "fixtures"
    dst.parent.mkdir(parents=True, exist_ok=True)
    shutil.copytree(src, dst)


def _write_file(path: Path, content: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(content, encoding="utf-8")


def _record(checks: list[dict[str, Any]], name: str, fn: Callable[[], None]) -> None:
    t0 = time.monotonic()
    fn()
    checks.append({"name": name, "status": "PASS", "duration_ms": round((time.monotonic() - t0) * 1000, 1)})


def _create_minimal_rust_repo(
    root: Path,
    *,
    with_game: str | None = None,
    game_lockfile: bool = True,
) -> None:
    """Create a fast, self-contained synthetic repo (zero external crates) with root + optional game."""
    _copy_fixtures(root)
    _write_file(
        root / "Cargo.toml",
        """[workspace]
resolver = "2"
members = ["crates/*"]
exclude = ["games/*"]

[workspace.lints.clippy]
disallowed_types = "deny"
disallowed_methods = "deny"
""",
    )
    _write_file(
        root / "clippy.toml",
        """disallowed-types = [
  { path = "i128", reason = "128-bit integers banned engine-wide" },
  { path = "u128", reason = "128-bit integers banned engine-wide" },
  { path = "f32", reason = "Floats banned in synthetic determinism test" },
]
""",
    )
    _write_file(
        root / "crates" / "owo-engine-math" / "Cargo.toml",
        """[package]
name = "owo-engine-math"
version = "0.1.0"
edition = "2024"

[features]
default = []
host_only = []

[lints]
workspace = true
""",
    )
    _write_file(
        root / "crates" / "owo-engine-math" / "src" / "lib.rs",
        """pub const HOST_ONLY_ENABLED: bool = cfg!(feature = "host_only");

pub fn add_i64(a: i64, b: i64) -> i64 {
    a.saturating_add(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds_deterministically() {
        assert_eq!(add_i64(2, 3), 5);
    }
}
""",
    )
    _write_file(
        root / "crates" / "owo-engine-daemon" / "Cargo.toml",
        """[package]
name = "owo-engine-daemon"
version = "0.1.0"
edition = "2024"

[dependencies]
owo-engine-math = { path = "../owo-engine-math", features = ["host_only"] }

[lints]
workspace = true
""",
    )
    _write_file(
        root / "crates" / "owo-engine-daemon" / "src" / "lib.rs",
        """pub fn daemon_ping() -> i64 {
    const { assert!(owo_engine_math::HOST_ONLY_ENABLED) };
    owo_engine_math::add_i64(1, 1)
}
""",
    )
    subprocess.run(
        ["cargo", "generate-lockfile"],
        cwd=str(root),
        env=_base_env(),
        check=True,
        capture_output=True,
        text=True,
    )

    if with_game is not None:
        game_dir = root / "games" / with_game
        _write_file(
            game_dir / "Cargo.toml",
            f"""[workspace] # isolated consumer workspace
resolver = "2"
members = ["."]

[package]
name = "{with_game}"
version = "0.1.0"
edition = "2024"

[dependencies]
owo-engine-math = {{ path = "../../crates/owo-engine-math" }}
""",
        )
        # Assert that root daemon's `host_only` feature does NOT leak into the isolated game workspace.
        _write_file(
            game_dir / "src" / "lib.rs",
            """pub fn game_tick(x: i64) -> i64 {
    const { assert!(!owo_engine_math::HOST_ONLY_ENABLED) };
    owo_engine_math::add_i64(x, 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn isolated_game_runs_without_feature_leak() {
        const { assert!(!owo_engine_math::HOST_ONLY_ENABLED) };
        assert_eq!(game_tick(41), 42);
    }
}
""",
        )
        if game_lockfile:
            subprocess.run(
                ["cargo", "generate-lockfile"],
                cwd=str(game_dir),
                env=_base_env(),
                check=True,
                capture_output=True,
                text=True,
            )


def _assert(cond: bool, msg: str) -> None:
    if not cond:
        raise AssertionError(msg)


def run_tier_1_unit(scratch: Path) -> list[dict[str, Any]]:
    checks: list[dict[str, Any]] = []

    def check_exists_exec() -> None:
        _assert(CI_SCRIPT.is_file(), f"missing {CI_SCRIPT}")
        _assert(os.access(CI_SCRIPT, os.X_OK), f"{CI_SCRIPT} is not executable")

    def check_help() -> None:
        res = _run_ci(["--help"])
        _assert(res.returncode == 0, f"--help exited {res.returncode}: {res.stderr}")
        _assert("Usage:" in res.stdout, f"--help missing Usage: {res.stdout!r}")

    def check_unknown_arg() -> None:
        res = _run_ci(["--definitely-unknown-flag"])
        _assert(res.returncode == 2, f"expected exit 2 on unknown flag, got {res.returncode}")
        _assert("unknown" in res.stderr.lower(), f"expected diagnostic in stderr: {res.stderr!r}")

    def check_invalid_stage() -> None:
        res = _run_ci(["--only", "nonexistent-stage"])
        _assert(res.returncode == 2, f"expected exit 2 on invalid --only, got {res.returncode}")
        _assert("invalid" in res.stderr.lower() or "stage" in res.stderr.lower(), f"missing diagnostic: {res.stderr!r}")

    def check_list_workspaces() -> None:
        res = _run_ci(["--list-workspaces"])
        _assert(res.returncode == 0, f"--list-workspaces failed: {res.stderr}")
        lines = [ln.strip() for ln in res.stdout.splitlines() if ln.strip()]
        expected_games = []
        games_root = REPO_ROOT / "games"
        if games_root.is_dir():
            expected_games = sorted(f"games/{p.name}" for p in games_root.iterdir() if p.is_dir())
        _assert(lines == ["root", *expected_games], f"expected {['root', *expected_games]!r}, got {lines!r}")

        synth = scratch / "unit-discovery"
        _write_file(synth / "Cargo.toml", "[workspace]\nmembers = []\n")
        _write_file(synth / "Cargo.lock", "# lock\n")
        for g in ("zeta-game", "alpha-game"):
            _write_file(synth / "games" / g / "Cargo.toml", "[workspace] # isolated\nmembers = [\".\"]\n")
        res2 = _run_ci(["--repo-root", str(synth), "--list-workspaces"])
        _assert(res2.returncode == 0, f"synthetic --list-workspaces failed: {res2.stderr}")
        lines2 = [ln.strip() for ln in res2.stdout.splitlines() if ln.strip()]
        _assert(
            lines2 == ["root", "games/alpha-game", "games/zeta-game"],
            f"expected deterministic sorted discovery, got {lines2!r}",
        )

        # Empty games/ directory must not crash under Bash 3.2 `set -u`
        empty_games = scratch / "unit-empty-games"
        _write_file(empty_games / "Cargo.toml", "[workspace]\nmembers = []\n")
        _write_file(empty_games / "Cargo.lock", "# lock\n")
        (empty_games / "games").mkdir(parents=True)
        res3 = _run_ci(["--repo-root", str(empty_games), "--list-workspaces"])
        _assert(res3.returncode == 0, f"empty games/ discovery failed: {res3.stderr}")
        _assert([ln.strip() for ln in res3.stdout.splitlines() if ln.strip()] == ["root"], f"unexpected: {res3.stdout!r}")

    def check_exit_code_propagation() -> None:
        res = _run_ci(["--workspace", "../outside"])
        _assert(res.returncode != 0, "expected non-zero exit for traversal --workspace")
        res2 = _run_ci(["--workspace", "games/does-not-exist"])
        _assert(res2.returncode != 0, "expected non-zero exit for unknown --workspace")

    _record(checks, "ci_sh_exists_and_executable", check_exists_exec)
    _record(checks, "help_flag", check_help)
    _record(checks, "unknown_flag_exits_2", check_unknown_arg)
    _record(checks, "invalid_stage_exits_2", check_invalid_stage)
    _record(checks, "workspace_discovery_root_and_games", check_list_workspaces)
    _record(checks, "exit_code_propagation_and_selector_guards", check_exit_code_propagation)
    return checks


def run_tier_2_integration(scratch: Path, target_dir: Path) -> list[dict[str, Any]]:
    checks: list[dict[str, Any]] = []

    def check_real_repo_passes() -> None:
        res = _run_ci([], target_dir=target_dir)
        _assert(res.returncode == 0, f"./ci.sh failed on real repo (rc={res.returncode}):\n{res.stdout}\n{res.stderr}")
        _assert("PASS" in res.stdout, f"expected PASS summary in stdout:\n{res.stdout}")

    def check_isolated_game_workspace_no_feature_leak() -> None:
        synth = scratch / "integ-isolated"
        _create_minimal_rust_repo(synth, with_game="demo-game")
        res = _run_ci(["--repo-root", str(synth)], target_dir=scratch / "target-integ-isolated")
        _assert(
            res.returncode == 0,
            f"./ci.sh failed on isolated root + games/demo-game (rc={res.returncode}):\n{res.stdout}\n{res.stderr}",
        )
        _assert("games/demo-game" in res.stdout, f"expected games/demo-game in stdout:\n{res.stdout}")

    def check_unset_target_dir_and_unlocked_game_bash32_safe() -> None:
        synth = scratch / "integ-bash32-empty-arrays"
        _create_minimal_rust_repo(synth, with_game="no-lock-game", game_lockfile=False)
        res = _run_ci(["--repo-root", str(synth), "--only", "test"], unset_target_dir=True)
        _assert(
            res.returncode == 0,
            f"./ci.sh failed with CARGO_TARGET_DIR unset + game without Cargo.lock:\n{res.stdout}\n{res.stderr}",
        )

    def check_injected_fmt_failure() -> None:
        synth = scratch / "integ-fmt-fail"
        _create_minimal_rust_repo(synth, with_game="demo-game")
        _write_file(
            synth / "games" / "demo-game" / "src" / "lib.rs",
            "pub fn   badly_formatted(  x:i64 )->i64{x+1}\n",
        )
        res = _run_ci(["--repo-root", str(synth), "--only", "fmt"], target_dir=scratch / "target-integ-fmt")
        _assert(res.returncode != 0, "expected non-zero exit on injected fmt violation")

    def check_fmt_excludes_vendored_path_dep_and_checks_root_members() -> None:
        synth = scratch / "integ-fmt-vendored"
        _create_minimal_rust_repo(synth, with_game="demo-game")
        # Add an intentionally unformatted read-only vendored path dependency outside workspace members.
        _write_file(
            synth / ".owo-spec" / "crates" / "vendored-dep" / "Cargo.toml",
            """[package]
name = "vendored-dep"
version = "0.1.0"
edition = "2024"
""",
        )
        _write_file(
            synth / ".owo-spec" / "crates" / "vendored-dep" / "src" / "lib.rs",
            "pub fn   vendored_unformatted(  x:i64 )->i64{x+1}\n",
        )
        root_toml = synth / "Cargo.toml"
        root_toml.write_text(
            root_toml.read_text(encoding="utf-8").replace(
                'exclude = ["games/*"]',
                'exclude = ["games/*", ".owo-spec/crates/vendored-dep"]',
            ),
            encoding="utf-8",
        )
        daemon_toml = synth / "crates" / "owo-engine-daemon" / "Cargo.toml"
        daemon_toml.write_text(
            daemon_toml.read_text(encoding="utf-8").replace(
                'owo-engine-math = { path = "../owo-engine-math", features = ["host_only"] }',
                'owo-engine-math = { path = "../owo-engine-math", features = ["host_only"] }\n'
                'vendored-dep = { path = "../../.owo-spec/crates/vendored-dep" }',
            ),
            encoding="utf-8",
        )
        subprocess.run(
            ["cargo", "generate-lockfile"],
            cwd=str(synth),
            env=_base_env(),
            check=True,
            capture_output=True,
            text=True,
        )
        res_ok = _run_ci(["--repo-root", str(synth), "--only", "fmt"], target_dir=scratch / "target-integ-fmt-vendored")
        _assert(
            res_ok.returncode == 0,
            f"fmt must not recurse into vendored path deps (rc={res_ok.returncode}):\n{res_ok.stdout}\n{res_ok.stderr}",
        )
        # Confirm root workspace member formatting drift is still caught.
        _write_file(
            synth / "crates" / "owo-engine-math" / "src" / "lib.rs",
            "pub fn   root_unformatted(  a:i64,b:i64 )->i64{a+b}\n",
        )
        res_fail = _run_ci(
            ["--repo-root", str(synth), "--only", "fmt"], target_dir=scratch / "target-integ-fmt-vendored"
        )
        _assert(res_fail.returncode != 0, "expected non-zero exit on root workspace member fmt violation")
        _assert(
            "Diff in" in (res_fail.stdout + res_fail.stderr),
            f"expected rustfmt diff output on root workspace member fmt violation:\n{res_fail.stdout}\n{res_fail.stderr}",
        )

    def check_injected_clippy_determinism_failure() -> None:
        synth = scratch / "integ-clippy-fail"
        _create_minimal_rust_repo(synth)
        _write_file(
            synth / "crates" / "owo-engine-math" / "src" / "lib.rs",
            """pub fn banned_float(a: f32) -> f32 {
    a
}
""",
        )
        res = _run_ci(["--repo-root", str(synth), "--only", "clippy"], target_dir=scratch / "target-integ-clippy")
        _assert(res.returncode != 0, "expected non-zero exit on injected f32 determinism violation")
        combined = res.stdout + res.stderr
        _assert("disallowed" in combined.lower() or "f32" in combined, f"expected clippy disallowed error:\n{combined}")

    def check_injected_test_failure() -> None:
        synth = scratch / "integ-test-fail"
        _create_minimal_rust_repo(synth, with_game="demo-game")
        _write_file(
            synth / "games" / "demo-game" / "src" / "lib.rs",
            """#[cfg(test)]
mod tests {
    #[test]
    fn intentional_failure() {
        assert_eq!(1, 2);
    }
}
""",
        )
        res = _run_ci(["--repo-root", str(synth), "--only", "test"], target_dir=scratch / "target-integ-test")
        _assert(res.returncode != 0, "expected non-zero exit on injected cargo test failure")

    _record(checks, "real_repo_ci_passes", check_real_repo_passes)
    _record(checks, "isolated_game_workspace_no_feature_leak", check_isolated_game_workspace_no_feature_leak)
    _record(checks, "unset_target_dir_and_unlocked_game_bash32_safe", check_unset_target_dir_and_unlocked_game_bash32_safe)
    _record(checks, "injected_fmt_failure_caught", check_injected_fmt_failure)
    _record(
        checks,
        "fmt_excludes_vendored_path_dep_and_checks_root_members",
        check_fmt_excludes_vendored_path_dep_and_checks_root_members,
    )
    _record(checks, "injected_clippy_determinism_failure_caught", check_injected_clippy_determinism_failure)
    _record(checks, "injected_test_failure_caught", check_injected_test_failure)
    return checks


def run_tier_3_sim(scratch: Path) -> list[dict[str, Any]]:
    checks: list[dict[str, Any]] = []

    def check_parity_hook_deterministic() -> None:
        r1 = _run_ci(["--only", "parity", "--dry-run-hooks"])
        r2 = _run_ci(["--only", "parity", "--dry-run-hooks"])
        _assert(r1.returncode == 0, f"parity dry-run 1 failed: {r1.stderr}")
        _assert(r2.returncode == 0, f"parity dry-run 2 failed: {r2.stderr}")
        _assert(r1.stdout == r2.stdout, f"parity dry-run output drifted:\n1: {r1.stdout}\n2: {r2.stdout}")
        _assert("[parity] PASS" in r1.stdout, f"missing parity PASS line:\n{r1.stdout}")

    def check_visual_hook_deterministic() -> None:
        expected_backend = "metal" if platform.system() == "Darwin" else "lavapipe"
        r1 = _run_ci(["--only", "visual", "--dry-run-hooks"])
        r2 = _run_ci(["--only", "visual", "--dry-run-hooks"])
        _assert(r1.returncode == 0, f"visual dry-run 1 failed: {r1.stderr}")
        _assert(r2.returncode == 0, f"visual dry-run 2 failed: {r2.stderr}")
        _assert(r1.stdout == r2.stdout, f"visual dry-run output drifted:\n1: {r1.stdout}\n2: {r2.stdout}")
        _assert(f"backend={expected_backend}" in r1.stdout, f"expected backend={expected_backend}:\n{r1.stdout}")

    def check_strict_hooks_fail_closed() -> None:
        r_vis = _run_ci(["--only", "visual", "--strict-hooks"])
        _assert(r_vis.returncode != 0, "expected --only visual --strict-hooks to fail closed without live runner")
        r_par = _run_ci(["--only", "parity", "--strict-hooks"])
        _assert(r_par.returncode != 0, "expected --only parity --strict-hooks to fail closed without live runner")

    def check_bad_fixture_fails_closed() -> None:
        synth = scratch / "sim-bad-fixture"
        _copy_fixtures(synth)
        _write_file(synth / "Cargo.toml", "[workspace]\nmembers = []\n")
        _write_file(synth / "Cargo.lock", "# lock\n")
        _write_file(
            synth / "scripts" / "ci" / "fixtures" / "visual-placeholder.json",
            json.dumps({"schema_version": 1, "kind": "visual-regression-placeholder", "ssim_threshold": True, "scenes": []}),
        )
        res = _run_ci(["--repo-root", str(synth), "--only", "visual", "--dry-run-hooks"])
        _assert(res.returncode != 0, "expected bool/invalid ssim_threshold fixture to fail closed")

    _record(checks, "parity_hook_deterministic_dry_run", check_parity_hook_deterministic)
    _record(checks, "visual_hook_deterministic_dry_run", check_visual_hook_deterministic)
    _record(checks, "strict_hooks_fail_closed", check_strict_hooks_fail_closed)
    _record(checks, "bad_placeholder_fixture_fails_closed", check_bad_fixture_fails_closed)
    return checks


def run_tier_4_fuzz(scratch: Path) -> list[dict[str, Any]]:
    checks: list[dict[str, Any]] = []

    def check_broken_game_crate() -> None:
        synth = scratch / "fuzz-broken-game"
        _create_minimal_rust_repo(synth, with_game="broken-game")
        _write_file(synth / "games" / "broken-game" / "src" / "lib.rs", "pub fn broken( -> { !@# }\n")
        res = _run_ci(["--repo-root", str(synth), "--only", "test"], target_dir=scratch / "target-fuzz-broken")
        _assert(res.returncode != 0, "broken game crate must fail ci.sh")

    def check_game_dir_missing_cargo_toml() -> None:
        synth = scratch / "fuzz-missing-cargo"
        _write_file(synth / "Cargo.toml", "[workspace]\nmembers = []\n")
        _write_file(synth / "Cargo.lock", "# lock\n")
        (synth / "games" / "ghost-game").mkdir(parents=True)
        res = _run_ci(["--repo-root", str(synth), "--list-workspaces"])
        _assert(res.returncode != 0, "games/ subdir missing Cargo.toml must fail fast")
        _assert("Cargo.toml" in res.stderr, f"expected clear diagnostic mentioning Cargo.toml: {res.stderr!r}")

    def check_non_isolated_game_missing_workspace_table() -> None:
        synth = scratch / "fuzz-non-isolated"
        _write_file(synth / "Cargo.toml", "[workspace]\nmembers = []\n")
        _write_file(synth / "Cargo.lock", "# lock\n")
        _write_file(
            synth / "games" / "leaker" / "Cargo.toml",
            "[package]\nname = \"leaker\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        )
        res = _run_ci(["--repo-root", str(synth), "--list-workspaces"])
        _assert(res.returncode != 0, "game Cargo.toml missing [workspace] must fail fast")
        _assert("[workspace]" in res.stderr, f"expected clear [workspace] diagnostic: {res.stderr!r}")

    def check_dirty_lockfile() -> None:
        synth = scratch / "fuzz-dirty-lock"
        _create_minimal_rust_repo(synth)
        cargo_toml = synth / "crates" / "owo-engine-math" / "Cargo.toml"
        cargo_toml.write_text(cargo_toml.read_text(encoding="utf-8").replace('version = "0.1.0"', 'version = "0.2.0"'), encoding="utf-8")
        res = _run_ci(["--repo-root", str(synth), "--only", "test"], target_dir=scratch / "target-fuzz-lock")
        _assert(res.returncode != 0, "dirty Cargo.lock must fail fast under --locked")
        _assert("lock" in (res.stdout + res.stderr).lower(), f"expected lockfile diagnostic:\n{res.stderr}")

    def check_dir_symlink_escape() -> None:
        synth = scratch / "fuzz-dir-symlink"
        outside = scratch / "outside-target"
        outside.mkdir(parents=True)
        _write_file(outside / "Cargo.toml", "[workspace]\nmembers = []\n")
        _write_file(synth / "Cargo.toml", "[workspace]\nmembers = []\n")
        _write_file(synth / "Cargo.lock", "# lock\n")
        (synth / "games").mkdir(parents=True)
        os.symlink(outside, synth / "games" / "escaped")
        res = _run_ci(["--repo-root", str(synth), "--list-workspaces"])
        _assert(res.returncode != 0, "dir symlink escape in games/ must fail fast")
        _assert("symlink" in res.stderr.lower() or "escape" in res.stderr.lower(), f"expected symlink diagnostic: {res.stderr!r}")

    def check_file_and_broken_symlink_escape() -> None:
        synth = scratch / "fuzz-file-symlink"
        outside_toml = scratch / "outside-Cargo.toml"
        _write_file(outside_toml, "[workspace]\nmembers = []\n")
        _write_file(synth / "Cargo.toml", "[workspace]\nmembers = []\n")
        _write_file(synth / "Cargo.lock", "# lock\n")
        (synth / "games" / "sneaky").mkdir(parents=True)
        os.symlink(outside_toml, synth / "games" / "sneaky" / "Cargo.toml")
        res = _run_ci(["--repo-root", str(synth), "--list-workspaces"])
        _assert(res.returncode != 0, "file symlink escape for Cargo.toml must fail fast")
        _assert("symlink" in res.stderr.lower() or "escape" in res.stderr.lower(), f"expected symlink diagnostic: {res.stderr!r}")

        synth2 = scratch / "fuzz-broken-symlink"
        _write_file(synth2 / "Cargo.toml", "[workspace]\nmembers = []\n")
        _write_file(synth2 / "Cargo.lock", "# lock\n")
        (synth2 / "games").mkdir(parents=True)
        os.symlink(scratch / "does-not-exist", synth2 / "games" / "dangling")
        res2 = _run_ci(["--repo-root", str(synth2), "--list-workspaces"])
        _assert(res2.returncode != 0, "broken symlink in games/ must fail fast")
        _assert("symlink" in res2.stderr.lower(), f"expected broken symlink diagnostic: {res2.stderr!r}")

    def check_unexpected_paths() -> None:
        for bad in ("../etc", "games/../crates", "games/foo/bar", "/abs/path", "games/.hidden"):
            res = _run_ci(["--workspace", bad])
            _assert(res.returncode != 0, f"expected rejection of adversarial --workspace {bad!r}")

    _record(checks, "broken_game_crate_fails_fast", check_broken_game_crate)
    _record(checks, "missing_game_cargo_toml_fails_fast", check_game_dir_missing_cargo_toml)
    _record(checks, "non_isolated_game_fails_fast", check_non_isolated_game_missing_workspace_table)
    _record(checks, "dirty_lockfile_fails_fast", check_dirty_lockfile)
    _record(checks, "dir_symlink_escape_fails_fast", check_dir_symlink_escape)
    _record(checks, "file_and_broken_symlink_escape_fails_fast", check_file_and_broken_symlink_escape)
    _record(checks, "unexpected_paths_rejected", check_unexpected_paths)
    return checks


def main() -> int:
    parser = argparse.ArgumentParser(description="4-tier verification suite for BOOT-04 (root ci.sh)")
    parser.add_argument("--tier", choices=["unit", "integration", "sim", "fuzz", "all"], default="all")
    parser.add_argument("--scratch-dir", type=Path, default=None, help="Parent directory for isolated temporary run subdir")
    parser.add_argument("--target-dir", type=Path, default=None, help="CARGO_TARGET_DIR for real-repo integration check")
    args = parser.parse_args()

    if args.scratch_dir is not None:
        args.scratch_dir.mkdir(parents=True, exist_ok=True)
        scratch = Path(tempfile.mkdtemp(prefix="verify-boot-04-", dir=str(args.scratch_dir.resolve())))
    else:
        scratch = Path(tempfile.mkdtemp(prefix="verify-boot-04-"))

    target_dir = args.target_dir or (
        Path(os.environ["CARGO_TARGET_DIR"]) if "CARGO_TARGET_DIR" in os.environ else scratch / "target-real"
    )

    report: dict[str, Any] = {"suite": "verify-boot-04", "tiers": {}}
    try:
        tiers = ["unit", "integration", "sim", "fuzz"] if args.tier == "all" else [args.tier]
        for t in tiers:
            if t == "unit":
                report["tiers"]["tier_1_unit"] = run_tier_1_unit(scratch)
            elif t == "integration":
                report["tiers"]["tier_2_integration"] = run_tier_2_integration(scratch, target_dir)
            elif t == "sim":
                report["tiers"]["tier_3_sim"] = run_tier_3_sim(scratch)
            elif t == "fuzz":
                report["tiers"]["tier_4_fuzz"] = run_tier_4_fuzz(scratch)
        report["status"] = "PASS"
        print(json.dumps(report, indent=2))
        return 0
    except Exception as exc:
        report["status"] = "FAIL"
        report["error"] = str(exc)
        print(json.dumps(report, indent=2), file=sys.stderr)
        return 1
    finally:
        if scratch.exists():
            shutil.rmtree(scratch, ignore_errors=True)


if __name__ == "__main__":
    raise SystemExit(main())
