#!/usr/bin/env python3
"""Fail-closed additive-only guard for golden .tape replay baselines.

Compares <base>..<head> via `git diff --raw -z --no-renames` so renames,
binary patches, whitespace, quotes, leading dashes, case collisions, and
non-UTF-8 paths cannot bypass verification.

Exit codes:
  0  No golden .tape violations (only strictly additive 100644 .tape files).
  1  One or more policy violations detected (deleted, modified, type-changed,
     symlinked, gitlink, non-100644, symlink-ancestor, or case-collision .tape).
  2  Invalid CLI arguments, invalid git refs, or git subprocess error.
"""

from __future__ import annotations

import argparse
import json
import subprocess
import sys
from pathlib import Path
from typing import Any


EMPTY_TREE_SHA = "4b825dc642cb6eb9a060e54bf8d69288fbee4904"
ZERO_SHA = "0" * 40

STATUS_REASONS = {
    "D": "deleted",
    "M": "modified",
    "T": "type-changed",
    "U": "unmerged",
}


class GuardError(RuntimeError):
    """Raised on invalid input or git failure (exits 2)."""


def _safe_display(path: str) -> str:
    """Convert surrogate-escaped git paths to valid UTF-8 for JSON/stderr."""
    return path.encode("utf-8", errors="surrogateescape").decode("utf-8", errors="backslashreplace")


def _run_git_bytes(repo: Path, args: list[str]) -> bytes:
    try:
        proc = subprocess.run(
            ["git", *args],
            cwd=str(repo),
            capture_output=True,
            check=False,
        )
    except (OSError, ValueError) as exc:
        raise GuardError(f"failed to execute git: {exc}") from exc
    if proc.returncode != 0:
        stderr = proc.stderr.decode("utf-8", errors="replace").strip()
        raise GuardError(f"git {' '.join(args)} failed (rc={proc.returncode}): {stderr}")
    return proc.stdout


def _resolve_commit(repo: Path, ref: str, *, allow_zero: bool = False) -> str:
    if not ref or ref.startswith("-") or "\x00" in ref:
        raise GuardError(f"invalid git ref: {ref!r}")
    if allow_zero and ref == ZERO_SHA:
        return EMPTY_TREE_SHA
    out = _run_git_bytes(repo, ["rev-parse", "--verify", "--quiet", f"{ref}^{{commit}}"])
    resolved = out.decode("utf-8", errors="strict").strip()
    if not resolved:
        raise GuardError(f"could not resolve commit ref: {ref!r}")
    return resolved


def _is_tape_path(path: str) -> bool:
    basename = path.rsplit("/", 1)[-1]
    return basename.lower().endswith(".tape")


def _parse_raw_z_diff(raw: bytes) -> list[dict[str, str]]:
    if not raw:
        return []
    tokens = raw.split(b"\x00")
    if tokens and tokens[-1] == b"":
        tokens.pop()
    entries: list[dict[str, str]] = []
    idx = 0
    while idx < len(tokens):
        meta = tokens[idx].decode("utf-8", errors="surrogateescape")
        idx += 1
        if not meta.startswith(":"):
            raise GuardError(f"unexpected git diff --raw record header: {_safe_display(meta)!r}")
        parts = meta[1:].split(" ")
        if len(parts) != 5:
            raise GuardError(f"malformed git diff --raw metadata: {_safe_display(meta)!r}")
        src_mode, dst_mode, src_sha, dst_sha, status = parts
        if idx >= len(tokens):
            raise GuardError("truncated git diff --raw -z stream (missing path)")
        path = tokens[idx].decode("utf-8", errors="surrogateescape")
        idx += 1
        record = {
            "src_mode": src_mode,
            "dst_mode": dst_mode,
            "src_sha": src_sha,
            "dst_sha": dst_sha,
            "status": status,
            "path": path,
        }
        if status.startswith(("R", "C")):
            if idx >= len(tokens):
                raise GuardError("truncated git diff --raw -z stream (missing rename dst)")
            record["dst_path"] = tokens[idx].decode("utf-8", errors="surrogateescape")
            idx += 1
        entries.append(record)
    return entries


def _inspect_head_tree(repo: Path, tree_ref: str) -> tuple[set[str], dict[str, list[str]]]:
    """Return (symlink_paths, casefolded_tape_paths) for tree_ref."""
    raw = _run_git_bytes(repo, ["ls-tree", "-r", "-z", tree_ref])
    if not raw:
        return set(), {}
    symlinks: set[str] = set()
    tapes_by_fold: dict[str, list[str]] = {}
    for entry in raw.split(b"\x00"):
        if not entry:
            continue
        tab_idx = entry.find(b"\t")
        if tab_idx == -1:
            raise GuardError("malformed git ls-tree -z entry")
        header = entry[:tab_idx].decode("utf-8", errors="strict")
        path = entry[tab_idx + 1 :].decode("utf-8", errors="surrogateescape")
        mode = header.split(" ", 1)[0]
        if mode == "120000":
            symlinks.add(path)
        if _is_tape_path(path):
            tapes_by_fold.setdefault(path.casefold(), []).append(path)
    return symlinks, tapes_by_fold


def _has_symlink_ancestor(path: str, symlinks: set[str]) -> bool:
    if not symlinks:
        return False
    parts = path.split("/")
    for i in range(1, len(parts)):
        if "/".join(parts[:i]) in symlinks:
            return True
    return False


def evaluate_diff(repo: Path, base_ref: str, head_ref: str) -> dict[str, Any]:
    if not repo.is_dir():
        raise GuardError(f"repository path does not exist: {repo}")
    base_tree = _resolve_commit(repo, base_ref, allow_zero=True)
    head_commit = _resolve_commit(repo, head_ref, allow_zero=False)

    raw_diff = _run_git_bytes(
        repo,
        ["diff", "--raw", "-z", "--no-renames", base_tree, head_commit],
    )
    records = _parse_raw_z_diff(raw_diff)

    added_tapes: list[str] = []
    violations: list[dict[str, str]] = []

    for rec in records:
        path = rec["path"]
        dst_path = rec.get("dst_path")
        status = rec["status"]
        dst_mode = rec["dst_mode"]

        if not _is_tape_path(path) and not (dst_path and _is_tape_path(dst_path)):
            continue

        if status == "A":
            if dst_mode == "120000":
                violations.append(
                    {"path": _safe_display(path), "status": status, "mode": dst_mode, "reason": "symlink-tape"}
                )
            elif dst_mode == "160000":
                violations.append(
                    {"path": _safe_display(path), "status": status, "mode": dst_mode, "reason": "gitlink-tape"}
                )
            elif dst_mode != "100644":
                violations.append(
                    {"path": _safe_display(path), "status": status, "mode": dst_mode, "reason": "invalid-mode"}
                )
            else:
                added_tapes.append(path)
        else:
            reason = STATUS_REASONS.get(status, f"disallowed-status:{status}")
            violations.append(
                {
                    "path": _safe_display(path),
                    "status": status,
                    "mode": dst_mode,
                    "reason": reason,
                }
            )

    if added_tapes:
        symlinks, tapes_by_fold = _inspect_head_tree(repo, head_commit)
        safe_added: list[str] = []
        for path in added_tapes:
            if _has_symlink_ancestor(path, symlinks):
                violations.append(
                    {
                        "path": _safe_display(path),
                        "status": "A",
                        "mode": "100644",
                        "reason": "symlink-ancestor",
                    }
                )
            elif len(tapes_by_fold.get(path.casefold(), ())) > 1:
                violations.append(
                    {
                        "path": _safe_display(path),
                        "status": "A",
                        "mode": "100644",
                        "reason": "case-collision",
                    }
                )
            else:
                safe_added.append(_safe_display(path))
        added_tapes = safe_added

    return {
        "status": "pass" if not violations else "fail",
        "base": base_tree,
        "head": head_commit,
        "added_tapes": added_tapes,
        "violations": violations,
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Enforce additive-only golden .tape replay baselines."
    )
    parser.add_argument("--base", required=True, help="Base commit SHA/ref (or 40 zeros for empty tree)")
    parser.add_argument("--head", required=True, help="Head commit SHA/ref")
    parser.add_argument("--repo", default=".", help="Path to git repository (default: .)")
    parser.add_argument("--json", action="store_true", help="Emit JSON result to stdout")
    args = parser.parse_args(argv)

    try:
        if "\x00" in args.repo:
            raise GuardError("invalid repository path: contains NUL byte")
        try:
            repo_path = Path(args.repo).resolve()
        except (OSError, ValueError) as exc:
            raise GuardError(f"invalid repository path: {exc}") from exc
        result = evaluate_diff(repo_path, args.base, args.head)
    except GuardError as exc:
        if args.json:
            print(json.dumps({"status": "error", "error": str(exc)}, indent=2))
        else:
            print(f"check-golden-tapes: error: {exc}", file=sys.stderr)
        return 2

    if args.json:
        print(json.dumps(result, indent=2))
    else:
        if result["status"] == "pass":
            print(
                f"check-golden-tapes: PASS base={result['base'][:12]} "
                f"head={result['head'][:12]} added_tapes={len(result['added_tapes'])}"
            )
        else:
            print(
                f"check-golden-tapes: FAIL ({len(result['violations'])} violation(s)):",
                file=sys.stderr,
            )
            for v in result["violations"]:
                print(
                    f"  - {v['path']}: reason={v['reason']} status={v['status']} mode={v['mode']}",
                    file=sys.stderr,
                )

    return 0 if result["status"] == "pass" else 1


if __name__ == "__main__":
    raise SystemExit(main())
