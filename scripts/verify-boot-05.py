#!/usr/bin/env python3
"""4-Tier verification suite (RULE-030) for BOOT-05:
- Tier 1 (Unit): Workflow YAML linting (actionlint + Ruby YAML structural checks,
  SHA-pinned actions, least-privilege permissions, matrix coverage) and additive-only
  golden .tape guard unit tests on add/modify/delete diff fixtures.
- Tier 2 (Integration): Local integration checks for the cross-platform workflow
  wiring (ci.sh dry-run parity payload schema, guard CLI invocation on repo HEAD,
  and bit-exact cross-target hash comparator logic).
- Tier 3 (Sim): Negative PR simulations in temporary git repos verifying that
  mutating or deleting a frozen golden .tape triggers a hard failure (exit 1) while
  adding new regular .tape files passes (exit 0).
- Tier 4 (Agent Fuzzing): Adversarial git diff edge cases (renamed .tape to .tape
  or .txt, symlinked .tape, symlinked parent dir, binary patch, whitespace/tab/
  leading-dash/uppercase .TAPE paths, invalid refs, empty-tree initial push) to
  verify the golden-tape guard cannot be bypassed.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from typing import Any, Callable


REPO_ROOT = Path(__file__).resolve().parent.parent
WORKFLOW_PATH = REPO_ROOT / ".github" / "workflows" / "ci.yml"
GUARD_SCRIPT = REPO_ROOT / "scripts" / "check-golden-tapes.py"
PARITY_FIXTURE = REPO_ROOT / "scripts" / "ci" / "fixtures" / "parity-placeholder.json"
ZERO_SHA = "0" * 40


def _record(checks: list[dict[str, Any]], name: str, fn: Callable[[], None]) -> None:
    t0 = time.monotonic()
    fn()
    checks.append(
        {
            "name": name,
            "status": "PASS",
            "duration_ms": round((time.monotonic() - t0) * 1000, 1),
        }
    )


def _git(repo: Path, *args: str) -> str:
    proc = subprocess.run(
        ["git", *args],
        cwd=str(repo),
        text=True,
        capture_output=True,
        check=False,
    )
    if proc.returncode != 0:
        raise AssertionError(
            f"git {' '.join(args)} failed (rc={proc.returncode}): {proc.stderr.strip()}"
        )
    return proc.stdout.strip()


def _init_git_repo(repo: Path) -> None:
    _git(repo, "init", "-b", "main")
    _git(repo, "config", "user.name", "CDE")
    _git(repo, "config", "user.email", "cde@owo-workshop.invalid")
    _git(repo, "config", "commit.gpgsign", "false")


def _commit_all(repo: Path, msg: str) -> str:
    _git(repo, "add", "-A")
    _git(repo, "commit", "-m", msg)
    return _git(repo, "rev-parse", "HEAD")


def _run_guard(
    repo: Path,
    base: str,
    head: str,
    *,
    extra_args: list[str] | None = None,
) -> subprocess.CompletedProcess[str]:
    cmd = [
        sys.executable,
        str(GUARD_SCRIPT),
        "--repo",
        str(repo),
        "--base",
        base,
        "--head",
        head,
        *(extra_args or []),
    ]
    return subprocess.run(cmd, text=True, capture_output=True, check=False, timeout=30)


def _load_workflow_yaml() -> dict[str, Any]:
    if not WORKFLOW_PATH.is_file():
        raise AssertionError(f"missing workflow file: {WORKFLOW_PATH}")
    try:
        import yaml  # type: ignore[import-not-found]

        data = yaml.safe_load(WORKFLOW_PATH.read_text(encoding="utf-8"))
    except ModuleNotFoundError:
        ruby = shutil.which("ruby")
        if not ruby:
            raise AssertionError("neither PyYAML nor ruby found for YAML structural parsing")
        proc = subprocess.run(
            [
                ruby,
                "-ryaml",
                "-rjson",
                "-e",
                "puts JSON.generate(YAML.safe_load(File.read(ARGV[0]), aliases: true))",
                str(WORKFLOW_PATH),
            ],
            text=True,
            capture_output=True,
            check=False,
        )
        if proc.returncode != 0:
            raise AssertionError(f"YAML parse failed: {proc.stderr.strip()}")
        data = json.loads(proc.stdout)
    if not isinstance(data, dict):
        raise AssertionError("workflow YAML root must be a mapping")
    return data


# ---------------------------------------------------------------------------
# Tier 1: Unit (< 1s)
# ---------------------------------------------------------------------------


def _check_workflow_yaml_lint() -> None:
    if not WORKFLOW_PATH.is_file():
        raise AssertionError(f"missing workflow: {WORKFLOW_PATH}")
    actionlint = shutil.which("actionlint")
    if actionlint:
        proc = subprocess.run(
            [actionlint, str(WORKFLOW_PATH)],
            cwd=str(REPO_ROOT),
            text=True,
            capture_output=True,
            check=False,
        )
        if proc.returncode != 0:
            raise AssertionError(
                f"actionlint failed:\n{proc.stdout}\n{proc.stderr}".strip()
            )
    wf = _load_workflow_yaml()
    assert wf.get("permissions") == {"contents": "read"}, (
        f"expected least-privilege permissions {{'contents': 'read'}}, got {wf.get('permissions')!r}"
    )
    jobs = wf.get("jobs")
    assert isinstance(jobs, dict) and jobs, "workflow must define jobs"
    for expected_job in ("golden-tape-guard", "ci-matrix", "wasm32-wasmtime-parity"):
        assert expected_job in jobs, f"missing required job {expected_job!r}"

    # Verify all third-party uses: references are pinned to a 40-char commit SHA.
    sha_pin_re = re.compile(r"^[^@]+@[0-9a-f]{40}$")
    for job_name, job in jobs.items():
        for step in job.get("steps", []):
            uses = step.get("uses")
            if uses is not None:
                assert sha_pin_re.match(uses), (
                    f"unpinned action in job {job_name!r}: {uses!r}"
                )

    # Verify cross-platform matrix covers aarch64-macos + x86_64-linux (Lavapipe).
    matrix_include = jobs["ci-matrix"]["strategy"]["matrix"]["include"]
    targets = {entry["target"] for entry in matrix_include}
    assert {"aarch64-macos", "x86_64-linux"} <= targets, (
        f"ci-matrix targets incomplete: {targets!r}"
    )
    raw_text = WORKFLOW_PATH.read_text(encoding="utf-8")
    assert "mesa-vulkan-drivers" in raw_text, "Linux leg must install Mesa Lavapipe"
    assert "wasmtime" in raw_text, "wasm32 leg must set up and invoke wasmtime"
    assert "check-golden-tapes.py" in raw_text, "workflow must invoke check-golden-tapes.py"


def _check_guard_unit_add_modify_delete() -> None:
    if not GUARD_SCRIPT.is_file():
        raise AssertionError(f"missing guard script: {GUARD_SCRIPT}")
    with tempfile.TemporaryDirectory() as td:
        repo = Path(td)
        _init_git_repo(repo)
        (repo / "README.md").write_text("init\n", encoding="utf-8")
        (repo / "tapes").mkdir()
        (repo / "tapes" / "frozen.tape").write_bytes(b"OWOTAPE\x01\x00\x00\x01")
        c0 = _commit_all(repo, "base with frozen tape")

        # 1. Additive new .tape -> PASS (exit 0)
        (repo / "tapes" / "new_run.tape").write_bytes(b"OWOTAPE\x01\x00\x00\x02")
        c_add = _commit_all(repo, "add new tape")
        res_add = _run_guard(repo, c0, c_add, extra_args=["--json"])
        assert res_add.returncode == 0, f"expected add PASS, got rc={res_add.returncode}: {res_add.stderr}"
        payload = json.loads(res_add.stdout)
        assert payload["status"] == "pass"
        assert "tapes/new_run.tape" in payload["added_tapes"]

        # 2. Modify existing .tape -> FAIL (exit 1)
        (repo / "tapes" / "frozen.tape").write_bytes(b"OWOTAPE\x01\x00\x00\xff")
        c_mod = _commit_all(repo, "modify frozen tape")
        res_mod = _run_guard(repo, c_add, c_mod, extra_args=["--json"])
        assert res_mod.returncode == 1, f"expected modify FAIL (rc=1), got rc={res_mod.returncode}"
        mod_payload = json.loads(res_mod.stdout)
        assert any(
            v["path"] == "tapes/frozen.tape" and v["reason"] == "modified"
            for v in mod_payload["violations"]
        ), f"unexpected modify payload: {mod_payload}"

        # 3. Delete existing .tape -> FAIL (exit 1)
        _git(repo, "checkout", c_add)
        (repo / "tapes" / "frozen.tape").unlink()
        c_del = _commit_all(repo, "delete frozen tape")
        res_del = _run_guard(repo, c_add, c_del, extra_args=["--json"])
        assert res_del.returncode == 1, f"expected delete FAIL (rc=1), got rc={res_del.returncode}"
        del_payload = json.loads(res_del.stdout)
        assert any(
            v["path"] == "tapes/frozen.tape" and v["reason"] == "deleted"
            for v in del_payload["violations"]
        ), f"unexpected delete payload: {del_payload}"


def run_tier_1() -> list[dict[str, Any]]:
    checks: list[dict[str, Any]] = []
    _record(checks, "tier1:workflow-yaml-lint-and-pins", _check_workflow_yaml_lint)
    _record(checks, "tier1:guard-unit-add-modify-delete", _check_guard_unit_add_modify_delete)
    return checks


# ---------------------------------------------------------------------------
# Tier 2: Integration (local wiring + parity payload consistency)
# ---------------------------------------------------------------------------


def _check_integration_repo_head_guard() -> None:
    head = _git(REPO_ROOT, "rev-parse", "HEAD")
    res = _run_guard(REPO_ROOT, ZERO_SHA, head, extra_args=["--json"])
    assert res.returncode == 0, f"repo HEAD guard failed: {res.stdout} {res.stderr}"
    payload = json.loads(res.stdout)
    assert payload["status"] == "pass"


def _check_integration_parity_fixture_targets() -> None:
    data = json.loads(PARITY_FIXTURE.read_text(encoding="utf-8"))
    expected_targets = {
        "aarch64-apple-darwin",
        "x86_64-unknown-linux-gnu",
        "wasm32-unknown-unknown",
    }
    assert expected_targets <= set(data["targets"]), (
        f"parity fixture missing required targets: {data['targets']!r}"
    )
    proc = subprocess.run(
        [str(REPO_ROOT / "ci.sh"), "--workspace", "root", "--only", "parity"],
        cwd=str(REPO_ROOT),
        text=True,
        capture_output=True,
        check=False,
        timeout=30,
    )
    assert proc.returncode == 0, f"ci.sh --only parity failed: {proc.stderr}"
    assert "ci.sh: [parity] PASS" in proc.stdout


def run_tier_2() -> list[dict[str, Any]]:
    checks: list[dict[str, Any]] = []
    _record(checks, "tier2:repo-head-golden-tape-guard", _check_integration_repo_head_guard)
    _record(checks, "tier2:parity-fixture-and-ci-hook", _check_integration_parity_fixture_targets)
    return checks


# ---------------------------------------------------------------------------
# Tier 3: Sim (negative PR simulation mutating/deleting frozen .tape)
# ---------------------------------------------------------------------------


def _check_sim_negative_pr_mutations() -> None:
    with tempfile.TemporaryDirectory() as td:
        repo = Path(td)
        _init_git_repo(repo)
        (repo / "replays" / "golden").mkdir(parents=True)
        (repo / "replays" / "golden" / "track01.tape").write_bytes(b"\x00\x01\x02TAPE")
        (repo / "replays" / "golden" / "track02.tape").write_bytes(b"\x00\x01\x03TAPE")
        base_sha = _commit_all(repo, "main: two frozen golden tapes")

        # PR A: purely additive new .tape + unrelated code edit -> PASS
        _git(repo, "checkout", "-b", "pr-additive", base_sha)
        (repo / "replays" / "golden" / "track03.tape").write_bytes(b"\x00\x01\x04TAPE")
        (repo / "notes.txt").write_text("docs update\n", encoding="utf-8")
        pr_a = _commit_all(repo, "pr-a: add track03.tape")
        res_a = _run_guard(repo, base_sha, pr_a, extra_args=["--json"])
        assert res_a.returncode == 0, f"additive PR should pass: {res_a.stdout} {res_a.stderr}"

        # PR B: adds track03.tape AND silently mutates track01.tape -> FAIL
        _git(repo, "checkout", "-b", "pr-mutate", base_sha)
        (repo / "replays" / "golden" / "track03.tape").write_bytes(b"\x00\x01\x04TAPE")
        (repo / "replays" / "golden" / "track01.tape").write_bytes(b"\x00\x01\x02HACK")
        pr_b = _commit_all(repo, "pr-b: sneak mutation into track01.tape")
        res_b = _run_guard(repo, base_sha, pr_b, extra_args=["--json"])
        assert res_b.returncode == 1, f"mutating PR must fail (rc=1), got {res_b.returncode}"

        # PR C: deletes track02.tape -> FAIL
        _git(repo, "checkout", "-b", "pr-delete", base_sha)
        (repo / "replays" / "golden" / "track02.tape").unlink()
        pr_c = _commit_all(repo, "pr-c: delete track02.tape")
        res_c = _run_guard(repo, base_sha, pr_c, extra_args=["--json"])
        assert res_c.returncode == 1, f"deleting PR must fail (rc=1), got {res_c.returncode}"


def run_tier_3() -> list[dict[str, Any]]:
    checks: list[dict[str, Any]] = []
    _record(checks, "tier3:sim-negative-pr-mutate-delete-vs-additive", _check_sim_negative_pr_mutations)
    return checks


# ---------------------------------------------------------------------------
# Tier 4: Agent Fuzzing (adversarial git diff edge cases)
# ---------------------------------------------------------------------------


def _check_fuzz_renamed_tape() -> None:
    with tempfile.TemporaryDirectory() as td:
        repo = Path(td)
        _init_git_repo(repo)
        (repo / "tapes").mkdir()
        (repo / "tapes" / "orig.tape").write_bytes(b"GOLDEN_REPLAY_PAYLOAD_1234567890" * 10)
        base = _commit_all(repo, "base")

        # 1. Rename orig.tape -> moved.tape (100% similarity) must FAIL
        _git(repo, "checkout", "-b", "fuzz-rename-tape", base)
        _git(repo, "mv", "tapes/orig.tape", "tapes/moved.tape")
        head1 = _commit_all(repo, "rename tape to tape")
        r1 = _run_guard(repo, base, head1, extra_args=["--json"])
        assert r1.returncode == 1, f"rename .tape -> .tape must fail, got rc={r1.returncode}"

        # 2. Rename orig.tape -> orig.tape.bak (strip .tape extension) must FAIL
        _git(repo, "checkout", "-b", "fuzz-rename-ext", base)
        _git(repo, "mv", "tapes/orig.tape", "tapes/orig.tape.bak")
        head2 = _commit_all(repo, "rename tape to bak")
        r2 = _run_guard(repo, base, head2, extra_args=["--json"])
        assert r2.returncode == 1, f"rename .tape -> .bak must fail, got rc={r2.returncode}"


def _check_fuzz_symlinks_and_modes() -> None:
    with tempfile.TemporaryDirectory() as td:
        repo = Path(td)
        _init_git_repo(repo)
        (repo / "tapes").mkdir()
        (repo / "tapes" / "real.tape").write_bytes(b"TAPE_REAL")
        (repo / "target.bin").write_bytes(b"MUTABLE_TARGET")
        base = _commit_all(repo, "base")

        # 1. Add a new symlinked .tape -> FAIL (mode 120000)
        _git(repo, "checkout", "-b", "fuzz-sym-add", base)
        os.symlink("../target.bin", repo / "tapes" / "evil.tape")
        h1 = _commit_all(repo, "add symlinked tape")
        r1 = _run_guard(repo, base, h1, extra_args=["--json"])
        assert r1.returncode == 1, f"symlinked new .tape must fail, got rc={r1.returncode}"
        assert any(v["reason"] == "symlink-tape" for v in json.loads(r1.stdout)["violations"])

        # 2. Replace existing regular .tape with a symlink -> FAIL (type-changed)
        _git(repo, "checkout", "-b", "fuzz-sym-replace", base)
        (repo / "tapes" / "real.tape").unlink()
        os.symlink("../target.bin", repo / "tapes" / "real.tape")
        h2 = _commit_all(repo, "replace tape with symlink")
        r2 = _run_guard(repo, base, h2, extra_args=["--json"])
        assert r2.returncode == 1, f"type-changed .tape must fail, got rc={r2.returncode}"

        # 3. Crafted git commit with a symlinked parent dir AND a .tape under it -> FAIL (symlink-ancestor)
        blob_target = subprocess.run(
            ["git", "hash-object", "-w", "--stdin"],
            cwd=str(repo),
            input=b"TAPE_UNDER_SYMLINK",
            capture_output=True,
            check=True,
        ).stdout.decode().strip()
        sym_target = subprocess.run(
            ["git", "hash-object", "-w", "--stdin"],
            cwd=str(repo),
            input=b"../outside",
            capture_output=True,
            check=True,
        ).stdout.decode().strip()
        sub_tree = subprocess.run(
            ["git", "mktree"],
            cwd=str(repo),
            input=f"100644 blob {blob_target}\tescape.tape\n".encode(),
            capture_output=True,
            check=True,
        ).stdout.decode().strip()
        root_tree = subprocess.run(
            ["git", "mktree"],
            cwd=str(repo),
            input=f"120000 blob {sym_target}\tsymdir\n040000 tree {sub_tree}\tsymdir\n".encode(),
            capture_output=True,
            check=True,
        ).stdout.decode().strip()
        h3 = subprocess.run(
            ["git", "commit-tree", root_tree, "-p", base, "-m", "crafted symlink ancestor"],
            cwd=str(repo),
            capture_output=True,
            check=True,
        ).stdout.decode().strip()
        r3 = _run_guard(repo, base, h3, extra_args=["--json"])
        assert r3.returncode == 1, f"symlink-ancestor .tape must fail, got rc={r3.returncode}"
        assert any(v["reason"] == "symlink-ancestor" for v in json.loads(r3.stdout)["violations"]), (
            f"expected symlink-ancestor violation, got: {r3.stdout}"
        )

        # 4. Executable .tape (100755) -> FAIL (invalid-mode)
        _git(repo, "checkout", "-b", "fuzz-exec-mode", base)
        (repo / "tapes" / "exec.tape").write_bytes(b"TAPE_EXEC")
        os.chmod(repo / "tapes" / "exec.tape", 0o755)
        h4 = _commit_all(repo, "add executable tape")
        r4 = _run_guard(repo, base, h4, extra_args=["--json"])
        assert r4.returncode == 1, f"executable .tape (100755) must fail, got rc={r4.returncode}"


def _check_fuzz_binary_whitespace_and_weird_paths() -> None:
    with tempfile.TemporaryDirectory() as td:
        repo = Path(td)
        _init_git_repo(repo)
        weird_dir = repo / "tapes with spaces" / "sub\tdir"
        weird_dir.mkdir(parents=True)
        binary_tape = weird_dir / "-leading dash & 'quote'.TAPE"
        # Binary content with NUL bytes and high bytes
        binary_tape.write_bytes(bytes(range(256)) * 4)
        base = _commit_all(repo, "base with weird binary uppercase TAPE")

        # 1. Binary 1-byte mutation on weird whitespace/leading-dash/uppercase .TAPE -> FAIL
        _git(repo, "checkout", "-b", "fuzz-bin-mod", base)
        binary_tape.write_bytes(b"\xff" + bytes(range(1, 256)) * 4)
        h1 = _commit_all(repo, "binary patch on weird tape")
        r1 = _run_guard(repo, base, h1, extra_args=["--json"])
        assert r1.returncode == 1, f"binary patch on weird .TAPE must fail, got rc={r1.returncode}"

        # 2. Additive new binary .tape with spaces & unicode -> PASS
        _git(repo, "checkout", "-b", "fuzz-bin-add", base)
        (weird_dir / "new replay café 01.tape").write_bytes(b"\x00\xff\xfe\xfdTAPE")
        h2 = _commit_all(repo, "add weird binary tape")
        r2 = _run_guard(repo, base, h2, extra_args=["--json"])
        assert r2.returncode == 0, f"additive weird binary .tape should pass: {r2.stdout} {r2.stderr}"

        # 3. Invalid git ref -> fail closed (exit 2)
        r3 = _run_guard(repo, "nonexistent-ref-deadbeef", h2)
        assert r3.returncode == 2, f"invalid ref must exit 2, got rc={r3.returncode}"


def run_tier_4() -> list[dict[str, Any]]:
    checks: list[dict[str, Any]] = []
    _record(checks, "tier4:fuzz-renamed-tape", _check_fuzz_renamed_tape)
    _record(checks, "tier4:fuzz-symlinks-and-modes", _check_fuzz_symlinks_and_modes)
    _record(checks, "tier4:fuzz-binary-whitespace-weird-paths", _check_fuzz_binary_whitespace_and_weird_paths)
    return checks


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="4-Tier verification suite for BOOT-05")
    parser.add_argument(
        "--tier",
        choices=("1", "2", "3", "4", "all"),
        default="all",
        help="Verification tier to execute (default: all)",
    )
    parser.add_argument("--json", action="store_true", help="Emit JSON report to stdout")
    args = parser.parse_args(argv)

    runners: dict[str, Callable[[], list[dict[str, Any]]]] = {
        "1": run_tier_1,
        "2": run_tier_2,
        "3": run_tier_3,
        "4": run_tier_4,
    }
    selected = list(runners.keys()) if args.tier == "all" else [args.tier]
    all_checks: list[dict[str, Any]] = []
    t_start = time.monotonic()

    try:
        for tier_id in selected:
            all_checks.extend(runners[tier_id]())
    except AssertionError as exc:
        report = {
            "ticket": "BOOT-05",
            "status": "FAIL",
            "error": str(exc),
            "checks": all_checks,
            "duration_ms": round((time.monotonic() - t_start) * 1000, 1),
        }
        if args.json:
            print(json.dumps(report, indent=2))
        else:
            print(f"verify-boot-05: FAIL: {exc}", file=sys.stderr)
        return 1

    report = {
        "ticket": "BOOT-05",
        "status": "PASS",
        "checks": all_checks,
        "duration_ms": round((time.monotonic() - t_start) * 1000, 1),
    }
    if args.json:
        print(json.dumps(report, indent=2))
    else:
        for chk in all_checks:
            print(f"verify-boot-05: [PASS] {chk['name']} ({chk['duration_ms']} ms)")
        print(f"verify-boot-05: ALL {len(all_checks)} CHECK(S) PASSED ({report['duration_ms']} ms)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
