#!/usr/bin/env python3
"""ADR-0003 Native-First Vetting Gate & Override Ratchet linter for OwO Engine.

Enforces the four structural ceilings pinned in `scripts/override-ceiling.json`:
1. `max_daemon_rs_file_loc`: max LOC across `crates/owo-engine-daemon/src/**/*.rs`.
2. `max_editor_core_js_loc`: LOC of `share/owo/ui/engine/editor-core.js`.
3. `max_hand_rolled_hashers`: hand-rolled FNV-1a hashers in `crates/*/src/` and `games/*/src/`.
4. `max_silent_drops`: audited silent-drop sites across daemon, asset streamer, sandbox, and web loader.

Strips Rust/JS comments and string literals before pattern matching so comments and
string constants never false-positive. Zero third-party dependencies (stdlib only).
"""

from __future__ import annotations

import argparse
import json
import pathlib
import re
import sys
import tempfile
from typing import Any

HAND_ROLLED_HASHER_RE = re.compile(
    r"(?:0xcbf2_?9ce4_?8422_?2325\b|\bfn\s+fnv1a[A-Za-z0-9_]*\s*\()"
)

RUST_SILENT_DROP_RULES: tuple[tuple[str, tuple[tuple[str, re.Pattern[str]], ...]], ...] = (
    (
        "crates/owo-engine-daemon/src/control.rs",
        (
            ("discarded handle_unix_connection result", re.compile(r"\blet\s+_\s*=\s*handle_unix_connection\s*\(")),
            ("silent spawn_res.is_err() drop", re.compile(r"\bif\s+spawn_res\.is_err\s*\(\s*\)")),
            ("silent Err(_) accept drop", re.compile(r"\bErr\s*\(\s*_\s*\)\s*=>\s*\{\s*continue\s*;\s*\}")),
            ("discarded validate_event_emit result", re.compile(r"\blet\s+_\s*=\s*validate_event_emit\s*\(")),
        ),
    ),
    (
        "crates/owo-engine-daemon/src/play.rs",
        (
            ("discarded guard.emit_event result", re.compile(r"\blet\s+_\s*=\s*guard\.emit_event\s*\(")),
        ),
    ),
    (
        "crates/owo-engine-asset/src/streamer.rs",
        (
            ("discarded poll_fetch_entry result", re.compile(r"\blet\s+_\s*=\s*self\.poll_fetch_entry\s*\(")),
        ),
    ),
    (
        "games/sxs-sandbox/src/sandbox.rs",
        (
            ("discarded apply_sxs_tuning_payload result", re.compile(r"\blet\s+_\s*=\s*apply_sxs_tuning_payload\s*\(")),
        ),
    ),
)

JS_NEW_PROXY_RE = re.compile(r"\bnew\s+Proxy\s*\(")

REQUIRED_CEILING_KEYS = (
    "max_daemon_rs_file_loc",
    "max_editor_core_js_loc",
    "max_hand_rolled_hashers",
    "max_silent_drops",
)


def is_ident_char(ch: str) -> bool:
    """Returns True for ASCII/Unicode identifier characters or underscore."""
    return ch.isalnum() or ch == "_"


def strip_rust_comments_and_strings(source: str) -> str:
    """Replaces Rust comments, string literals, and char literals with spaces while preserving line numbers."""
    n = len(source)
    i = 0
    out: list[str] = []

    if source.startswith("#!") and not source.startswith("#!["):
        newline = source.find("\n")
        if newline == -1:
            return ""
        out.append(" " * newline)
        out.append("\n")
        i = newline + 1

    while i < n:
        ch = source[i]

        # Raw string literals: r"...", r#"..."#, br#"..."#, cr#"..."#.
        if ch in ("r", "b", "c") and (i == 0 or not is_ident_char(source[i - 1])):
            j = i
            if ch in ("b", "c") and j + 1 < n and source[j + 1] == "r":
                j += 1
            if source[j] == "r":
                k = j + 1
                while k < n and source[k] == "#":
                    k += 1
                if k < n and source[k] == '"':
                    end_seq = '"' + "#" * (k - (j + 1))
                    i = k + 1
                    out.append(" ")
                    while i < n:
                        if source.startswith(end_seq, i):
                            i += len(end_seq)
                            break
                        if source[i] == "\n":
                            out.append("\n")
                        i += 1
                    continue

        # Byte or C string literals: b"...", c"...".
        if (
            ch in ("b", "c")
            and i + 1 < n
            and source[i + 1] == '"'
            and (i == 0 or not is_ident_char(source[i - 1]))
        ):
            i += 2
            out.append(" ")
            while i < n:
                if source[i] == "\\":
                    if i + 1 < n and source[i + 1] == "\n":
                        out.append("\n")
                    i += 2
                    continue
                if source[i] == "\n":
                    out.append("\n")
                if source[i] == '"':
                    i += 1
                    break
                i += 1
            continue

        # Normal string literals: "...".
        if ch == '"':
            i += 1
            out.append(" ")
            while i < n:
                if source[i] == "\\":
                    if i + 1 < n and source[i + 1] == "\n":
                        out.append("\n")
                    i += 2
                    continue
                if source[i] == "\n":
                    out.append("\n")
                if source[i] == '"':
                    i += 1
                    break
                i += 1
            continue

        # Char and byte-char literals ('x', '\n', '"', b'x') vs lifetimes ('a).
        if ch == "'" or (
            ch == "b"
            and i + 1 < n
            and source[i + 1] == "'"
            and (i == 0 or not is_ident_char(source[i - 1]))
        ):
            quote_idx = i + 1 if ch == "b" else i
            if quote_idx + 2 < n and source[quote_idx + 1] == "\\":
                k = quote_idx + 3
                while k < n and source[k] not in ("'", "\n"):
                    k += 1
                if k < n and source[k] == "'":
                    out.append(" ")
                    i = k + 1
                    continue
            elif (
                quote_idx + 2 < n
                and source[quote_idx + 2] == "'"
                and source[quote_idx + 1] != "\n"
            ):
                out.append(" ")
                i = quote_idx + 3
                continue
            out.append(ch)
            i += 1
            continue

        # Line comments: //, ///, //!.
        if ch == "/" and i + 1 < n and source[i + 1] == "/":
            while i < n and source[i] != "\n":
                i += 1
            continue

        # Nested block comments: /* ... */.
        if ch == "/" and i + 1 < n and source[i + 1] == "*":
            depth = 1
            i += 2
            out.append(" ")
            while i < n and depth > 0:
                if source[i] == "/" and i + 1 < n and source[i + 1] == "*":
                    depth += 1
                    i += 2
                elif source[i] == "*" and i + 1 < n and source[i + 1] == "/":
                    depth -= 1
                    i += 2
                else:
                    if source[i] == "\n":
                        out.append("\n")
                    i += 1
            continue

        out.append(ch)
        i += 1

    return "".join(out)


def strip_js_comments_and_strings(source: str) -> str:
    """Replaces JS comments and string/template literals with spaces while preserving line numbers."""
    n = len(source)
    i = 0
    out: list[str] = []

    while i < n:
        ch = source[i]

        # Line comment: //
        if ch == "/" and i + 1 < n and source[i + 1] == "/":
            while i < n and source[i] != "\n":
                i += 1
            continue

        # Block comment: /* ... */
        if ch == "/" and i + 1 < n and source[i + 1] == "*":
            i += 2
            out.append(" ")
            while i < n:
                if source[i] == "*" and i + 1 < n and source[i + 1] == "/":
                    i += 2
                    break
                if source[i] == "\n":
                    out.append("\n")
                i += 1
            continue

        # Single-quoted, double-quoted, or template string literal.
        if ch in ("'", '"', "`"):
            quote = ch
            i += 1
            out.append(" ")
            while i < n:
                if source[i] == "\\":
                    if i + 1 < n and source[i + 1] == "\n":
                        out.append("\n")
                    i += 2
                    continue
                if source[i] == "\n":
                    out.append("\n")
                if source[i] == quote:
                    i += 1
                    break
                i += 1
            continue

        out.append(ch)
        i += 1

    return "".join(out)


def line_number_at(text: str, offset: int) -> int:
    """Returns 1-based line number for a character offset in text."""
    return text.count("\n", 0, offset) + 1


def load_config(config_path: pathlib.Path) -> dict[str, int]:
    """Loads and validates `scripts/override-ceiling.json`."""
    if not config_path.is_file():
        raise ValueError(f"missing override ceiling config: {config_path}")
    try:
        raw: Any = json.loads(config_path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        raise ValueError(f"failed to parse {config_path}: {exc}") from exc

    if not isinstance(raw, dict):
        raise ValueError(f"config root must be a JSON object: {config_path}")
    if raw.get("schema_version") != 1:
        raise ValueError(f"unsupported schema_version in {config_path}: {raw.get('schema_version')!r}")
    ceilings = raw.get("ceilings")
    if not isinstance(ceilings, dict):
        raise ValueError(f"missing 'ceilings' object in {config_path}")

    parsed: dict[str, int] = {}
    for key in REQUIRED_CEILING_KEYS:
        val = ceilings.get(key)
        if isinstance(val, bool) or not isinstance(val, int) or val < 0:
            raise ValueError(f"ceiling '{key}' must be a non-negative integer, got {val!r}")
        parsed[key] = val
    return parsed


def measure_max_daemon_rs_loc(repo_root: pathlib.Path) -> tuple[int, str]:
    """Returns `(max_loc, rel_path)` across `crates/owo-engine-daemon/src/**/*.rs`."""
    daemon_src = repo_root / "crates" / "owo-engine-daemon" / "src"
    if not daemon_src.is_dir():
        raise ValueError(f"missing daemon src directory: {daemon_src}")

    rs_files = sorted(daemon_src.rglob("*.rs"))
    if not rs_files:
        raise ValueError(f"no .rs files found under {daemon_src}")

    max_loc = -1
    max_rel = ""
    for path in rs_files:
        loc = len(path.read_text(encoding="utf-8").splitlines())
        rel = path.relative_to(repo_root).as_posix()
        if loc > max_loc:
            max_loc = loc
            max_rel = rel
    return max_loc, max_rel


def measure_editor_core_js_loc(repo_root: pathlib.Path) -> int:
    """Returns LOC of `share/owo/ui/engine/editor-core.js`."""
    target = repo_root / "share" / "owo" / "ui" / "engine" / "editor-core.js"
    if not target.is_file():
        raise ValueError(f"missing editor-core.js: {target}")
    return len(target.read_text(encoding="utf-8").splitlines())


def find_hand_rolled_hashers(repo_root: pathlib.Path) -> list[str]:
    """Scans `crates/*/src/**/*.rs` and `games/*/src/**/*.rs` for hand-rolled FNV-1a hashers."""
    hits: list[str] = []
    for root_name in ("crates", "games"):
        parent = repo_root / root_name
        if not parent.is_dir():
            continue
        for member in sorted(parent.iterdir()):
            src_dir = member / "src"
            if not src_dir.is_dir():
                continue
            for rs_file in sorted(src_dir.rglob("*.rs")):
                stripped = strip_rust_comments_and_strings(rs_file.read_text(encoding="utf-8"))
                rel = rs_file.relative_to(repo_root).as_posix()
                for match in HAND_ROLLED_HASHER_RE.finditer(stripped):
                    line_no = line_number_at(stripped, match.start())
                    hits.append(f"{rel}:{line_no}: {match.group(0).strip()}")
    return hits


def find_silent_drops(repo_root: pathlib.Path) -> list[str]:
    """Finds audited silent-drop sites across Rust sources and `crates/owo-engine-web/web/*.js`."""
    hits: list[str] = []
    for rel_path, patterns in RUST_SILENT_DROP_RULES:
        full_path = repo_root / rel_path
        if not full_path.is_file():
            continue
        stripped = strip_rust_comments_and_strings(full_path.read_text(encoding="utf-8"))
        for label, pattern in patterns:
            for match in pattern.finditer(stripped):
                line_no = line_number_at(stripped, match.start())
                hits.append(f"{rel_path}:{line_no}: {label}")

    web_dir = repo_root / "crates" / "owo-engine-web" / "web"
    if web_dir.is_dir():
        for js_file in sorted(web_dir.glob("*.js")):
            stripped = strip_js_comments_and_strings(js_file.read_text(encoding="utf-8"))
            match = JS_NEW_PROXY_RE.search(stripped)
            if match is not None:
                rel = js_file.relative_to(repo_root).as_posix()
                line_no = line_number_at(stripped, match.start())
                hits.append(f"{rel}:{line_no}: catch-all new Proxy WASM import stub")
    return hits


def run_check(repo_root: pathlib.Path, config_path: pathlib.Path) -> tuple[int, list[str], list[str]]:
    """Runs all four ratchet checks. Returns `(exit_code, stdout_lines, stderr_lines)`."""
    try:
        ceilings = load_config(config_path)
        daemon_loc, daemon_file = measure_max_daemon_rs_loc(repo_root)
        editor_loc = measure_editor_core_js_loc(repo_root)
        hasher_hits = find_hand_rolled_hashers(repo_root)
        drop_hits = find_silent_drops(repo_root)
    except ValueError as exc:
        return 2, [], [f"override-ratchet error: {exc}"]

    actuals: dict[str, int] = {
        "max_daemon_rs_file_loc": daemon_loc,
        "max_editor_core_js_loc": editor_loc,
        "max_hand_rolled_hashers": len(hasher_hits),
        "max_silent_drops": len(drop_hits),
    }

    failures: list[str] = []
    if daemon_loc > ceilings["max_daemon_rs_file_loc"]:
        failures.append(
            f"max_daemon_rs_file_loc breach: {daemon_loc} > {ceilings['max_daemon_rs_file_loc']} ({daemon_file})"
        )
    if editor_loc > ceilings["max_editor_core_js_loc"]:
        failures.append(
            f"max_editor_core_js_loc breach: {editor_loc} > {ceilings['max_editor_core_js_loc']} (share/owo/ui/engine/editor-core.js)"
        )
    if len(hasher_hits) > ceilings["max_hand_rolled_hashers"]:
        failures.append(
            f"max_hand_rolled_hashers breach: {len(hasher_hits)} > {ceilings['max_hand_rolled_hashers']} "
            f"({'; '.join(hasher_hits)})"
        )
    if len(drop_hits) > ceilings["max_silent_drops"]:
        failures.append(
            f"max_silent_drops breach: {len(drop_hits)} > {ceilings['max_silent_drops']} "
            f"({'; '.join(drop_hits)})"
        )

    if failures:
        stderr_lines = ["override-ratchet FAILED (ADR-0003):"] + [f"  - {item}" for item in failures]
        return 1, [], stderr_lines

    stdout_lines = [
        (
            f"override-ratchet ok: "
            f"max_daemon_rs_loc={daemon_loc}/{ceilings['max_daemon_rs_file_loc']} ({daemon_file}), "
            f"editor_core_js_loc={editor_loc}/{ceilings['max_editor_core_js_loc']}, "
            f"hand_rolled_hashers={len(hasher_hits)}/{ceilings['max_hand_rolled_hashers']}, "
            f"silent_drops={len(drop_hits)}/{ceilings['max_silent_drops']}"
        )
    ]
    for key in REQUIRED_CEILING_KEYS:
        if actuals[key] < ceilings[key]:
            stdout_lines.append(
                f"ratchet-down hint: {key} actual={actuals[key]} < ceiling={ceilings[key]}; "
                f"lower scripts/override-ceiling.json"
            )
    return 0, stdout_lines, []


def _write(path: pathlib.Path, content: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(content, encoding="utf-8")


def _make_fixture_repo(
    root: pathlib.Path,
    *,
    daemon_lines: int = 20,
    editor_lines: int = 15,
    include_hasher: bool = True,
    include_drop: bool = True,
    include_proxy: bool = True,
    ceilings: dict[str, int] | None = None,
) -> pathlib.Path:
    cfg = ceilings or {
        "max_daemon_rs_file_loc": daemon_lines,
        "max_editor_core_js_loc": editor_lines,
        "max_hand_rolled_hashers": 1 if include_hasher else 0,
        "max_silent_drops": (1 if include_drop else 0) + (1 if include_proxy else 0),
    }
    cfg_path = root / "scripts" / "override-ceiling.json"
    _write(
        cfg_path,
        json.dumps(
            {
                "schema_version": 1,
                "adr": "docs/adr/0003-native-first-vetting-gate.md",
                "ratchet_policy": "ratchet-only-down",
                "ceilings": cfg,
            },
            indent=2,
        )
        + "\n",
    )
    daemon_body = "\n".join(f"// line {i}" for i in range(1, daemon_lines + 1)) + "\n"
    _write(root / "crates" / "owo-engine-daemon" / "src" / "lib.rs", daemon_body)

    limits_body = (
        "pub fn h() -> u64 { 0xcbf2_9ce4_8422_2325 }\n"
        if include_hasher
        else '// comment mentioning 0xcbf2_9ce4_8422_2325 and "fn fnv1a()"\npub fn h() -> u64 { 0 }\n'
    )
    _write(root / "crates" / "owo-engine-daemon" / "src" / "limits.rs", limits_body)

    control_body = (
        "pub fn f() { let _ = handle_unix_connection(); }\n"
        if include_drop
        else '// let _ = handle_unix_connection();\n/* Err(_) => { continue; } */\npub fn f() {}\n'
    )
    _write(root / "crates" / "owo-engine-daemon" / "src" / "control.rs", control_body)

    editor_body = "\n".join(f"// editor line {i}" for i in range(1, editor_lines + 1)) + "\n"
    _write(root / "share" / "owo" / "ui" / "engine" / "editor-core.js", editor_body)

    loader_body = (
        "const wasmImports = new Proxy({}, {});\n"
        if include_proxy
        else '// new Proxy({}, {});\nconst s = "new Proxy({}, {})";\n'
    )
    _write(root / "crates" / "owo-engine-web" / "web" / "loader.js", loader_body)
    return cfg_path


def run_self_test() -> int:
    """Runs unit self-tests in an isolated temporary directory."""
    # 1. Comment & string stripping tests.
    rust_sample = (
        '// 0xcbf2_9ce4_8422_2325\n'
        '/* nested /* let _ = handle_unix_connection(); */ */\n'
        'const S: &str = "let _ = guard.emit_event();";\n'
        'const R: &str = r#"0xcbf2_9ce4_8422_2325"#;\n'
        'pub fn ok() {}\n'
    )
    stripped_rs = strip_rust_comments_and_strings(rust_sample)
    assert "0xcbf2" not in stripped_rs, f"rust strip leaked constant: {stripped_rs!r}"
    assert "handle_unix_connection" not in stripped_rs, f"rust strip leaked comment: {stripped_rs!r}"
    assert "emit_event" not in stripped_rs, f"rust strip leaked string: {stripped_rs!r}"
    assert len(stripped_rs.splitlines()) == len(rust_sample.splitlines()), "rust strip altered line count"

    js_sample = (
        "// new Proxy({}, {})\n"
        "/* new Proxy({}, {}) */\n"
        "const a = 'new Proxy({}, {})';\n"
        'const b = "new Proxy({}, {})";\n'
        "const c = `new Proxy({}, {})`;\n"
        "const ok = 1;\n"
    )
    stripped_js = strip_js_comments_and_strings(js_sample)
    assert "Proxy" not in stripped_js, f"js strip leaked Proxy: {stripped_js!r}"
    assert len(stripped_js.splitlines()) == len(js_sample.splitlines()), "js strip altered line count"

    with tempfile.TemporaryDirectory(prefix="owo-ratchet-selftest-") as tmp:
        base = pathlib.Path(tmp)

        # 2. Exact ceiling pass (no ratchet-down hints).
        repo_ok = base / "pass"
        cfg_ok = _make_fixture_repo(repo_ok)
        rc, out, err = run_check(repo_ok, cfg_ok)
        assert rc == 0, f"expected pass rc=0, got {rc}: {err}"
        assert len(out) == 1 and out[0].startswith("override-ratchet ok:"), f"unexpected out: {out}"
        assert not err, f"unexpected err: {err}"

        # 3. Clean repo with comments/strings containing forbidden patterns -> passes with hints.
        repo_hint = base / "hint"
        cfg_hint = _make_fixture_repo(
            repo_hint,
            daemon_lines=10,
            editor_lines=10,
            include_hasher=False,
            include_drop=False,
            include_proxy=False,
            ceilings={
                "max_daemon_rs_file_loc": 20,
                "max_editor_core_js_loc": 20,
                "max_hand_rolled_hashers": 1,
                "max_silent_drops": 2,
            },
        )
        rc, out, err = run_check(repo_hint, cfg_hint)
        assert rc == 0, f"expected hint pass rc=0, got {rc}: {err}"
        hints = [line for line in out if line.startswith("ratchet-down hint:")]
        assert len(hints) == 4, f"expected 4 ratchet-down hints, got {out}"

        # 4. Ceiling breach on each metric -> fails with rc=1.
        for metric, kwargs in (
            ("max_daemon_rs_file_loc", {"daemon_lines": 21}),
            ("max_editor_core_js_loc", {"editor_lines": 16}),
            ("max_hand_rolled_hashers", {"include_hasher": True, "ceilings": {
                "max_daemon_rs_file_loc": 50,
                "max_editor_core_js_loc": 50,
                "max_hand_rolled_hashers": 0,
                "max_silent_drops": 5,
            }}),
            ("max_silent_drops", {"include_drop": True, "include_proxy": True, "ceilings": {
                "max_daemon_rs_file_loc": 50,
                "max_editor_core_js_loc": 50,
                "max_hand_rolled_hashers": 5,
                "max_silent_drops": 1,
            }}),
        ):
            repo_fail = base / f"fail-{metric}"
            ceilings_arg = kwargs.get(
                "ceilings",
                {
                    "max_daemon_rs_file_loc": 20,
                    "max_editor_core_js_loc": 15,
                    "max_hand_rolled_hashers": 1,
                    "max_silent_drops": 2,
                },
            )
            cfg_fail = _make_fixture_repo(
                repo_fail,
                daemon_lines=kwargs.get("daemon_lines", 20),
                editor_lines=kwargs.get("editor_lines", 15),
                include_hasher=kwargs.get("include_hasher", True),
                include_drop=kwargs.get("include_drop", True),
                include_proxy=kwargs.get("include_proxy", True),
                ceilings=ceilings_arg,
            )
            rc, out, err = run_check(repo_fail, cfg_fail)
            assert rc == 1, f"expected rc=1 for {metric}, got {rc} (out={out}, err={err})"
            assert any(metric in line for line in err), f"expected {metric} in stderr: {err}"

        # 5. Malformed config -> exits 2.
        bad_cfg = base / "bad.json"
        _write(bad_cfg, "{ not valid json")
        rc, _, err = run_check(repo_ok, bad_cfg)
        assert rc == 2, f"expected rc=2 for malformed config, got {rc} ({err})"

    print("override-ratchet self-test ok (5/5 checks passed)")
    return 0


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="ADR-0003 Native-First Vetting Gate & Override Ratchet linter."
    )
    parser.add_argument(
        "--repo-root",
        type=pathlib.Path,
        default=pathlib.Path(__file__).resolve().parent.parent,
        help="Repository root directory (default: parent of scripts/).",
    )
    parser.add_argument(
        "--config",
        type=pathlib.Path,
        default=None,
        help="Path to override-ceiling.json (default: <repo-root>/scripts/override-ceiling.json).",
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run built-in unit tests in a temporary directory and exit.",
    )
    return parser.parse_args(argv)


def main(argv: list[str]) -> int:
    args = parse_args(argv)
    if args.self_test:
        return run_self_test()

    repo_root = args.repo_root.resolve()
    config_path = args.config.resolve() if args.config else (repo_root / "scripts" / "override-ceiling.json")
    rc, stdout_lines, stderr_lines = run_check(repo_root, config_path)
    for line in stdout_lines:
        print(line)
    for line in stderr_lines:
        print(line, file=sys.stderr)
    return rc


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
