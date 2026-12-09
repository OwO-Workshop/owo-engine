#!/usr/bin/env python3
"""4-Tier verification suite (RULE-030) for BOOT-01:
- Tier 1 (Unit): Validate share/owo/components/engine.json against .owo-spec/schemas/v1/component-manifest.schema.json.
- Tier 2 (Integration): Fresh git clone governance (Apache-2.0, TRADEMARK.md, README/CONTRIBUTING/SECURITY/AGENTS) & .owo-spec/ checksum check.
- Tier 3 (Sim): Deterministic scripts/sync-spec.sh --check dry-run and clean re-sync hash reproducibility.
- Tier 4 (Agent Fuzzing): Malformed engine.json mutations (unknown CSP directives, missing fields, path traversal, etc.) fail closed with structured errors.
"""

from __future__ import annotations

import argparse
import copy
import hashlib
import json
import os
import random
import re
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from typing import Any


def _resolve_ref(root_schema: dict[str, Any], ref: str) -> dict[str, Any]:
    if not ref.startswith("#/"):
        raise ValueError(f"unsupported $ref: {ref}")
    node: Any = root_schema
    for part in ref[2:].split("/"):
        if not isinstance(node, dict) or part not in node:
            raise ValueError(f"unresolved $ref: {ref}")
        node = node[part]
    if not isinstance(node, dict):
        raise ValueError(f"$ref target is not an object: {ref}")
    return node


def _check_type(expected: str, value: Any) -> bool:
    if expected == "object":
        return isinstance(value, dict)
    if expected == "array":
        return isinstance(value, list)
    if expected == "string":
        return isinstance(value, str)
    if expected == "boolean":
        return isinstance(value, bool)
    if expected == "integer":
        return isinstance(value, int) and not isinstance(value, bool)
    if expected == "number":
        return isinstance(value, (int, float)) and not isinstance(value, bool)
    if expected == "null":
        return value is None
    return False


def validate_against_schema(
    instance: Any,
    schema: dict[str, Any],
    root_schema: dict[str, Any] | None = None,
    path: str = "$",
) -> list[dict[str, str]]:
    """Minimal Draft 2020-12 JSON Schema validator (stdlib-only) returning structured errors."""
    if root_schema is None:
        root_schema = schema
    errors: list[dict[str, str]] = []

    if "$ref" in schema:
        resolved = _resolve_ref(root_schema, schema["$ref"])
        merged = {k: v for k, v in schema.items() if k != "$ref"}
        errors.extend(validate_against_schema(instance, resolved, root_schema, path))
        if merged:
            errors.extend(validate_against_schema(instance, merged, root_schema, path))
        return errors

    if "const" in schema:
        expected_const = schema["const"]
        if type(instance) is not type(expected_const) or instance != expected_const:
            errors.append(
                {
                    "code": "const_mismatch",
                    "field": path,
                    "message": f"expected constant {expected_const!r}, got {instance!r}",
                }
            )

    if "enum" in schema:
        if not any(type(instance) is type(v) and instance == v for v in schema["enum"]):
            errors.append(
                {
                    "code": "enum_mismatch",
                    "field": path,
                    "message": f"value {instance!r} not in allowed enum {schema['enum']!r}",
                }
            )

    if "type" in schema:
        expected_type = schema["type"]
        if not _check_type(expected_type, instance):
            errors.append(
                {
                    "code": "type_mismatch",
                    "field": path,
                    "message": f"expected type {expected_type}, got {type(instance).__name__}",
                }
            )
            return errors

    if isinstance(instance, str):
        if "\x00" in instance:
            errors.append(
                {
                    "code": "nul_byte",
                    "field": path,
                    "message": "string must not contain NUL bytes",
                }
            )
        if "minLength" in schema and len(instance) < schema["minLength"]:
            errors.append(
                {
                    "code": "min_length",
                    "field": path,
                    "message": f"length {len(instance)} < minLength {schema['minLength']}",
                }
            )
        if "maxLength" in schema and len(instance) > schema["maxLength"]:
            errors.append(
                {
                    "code": "max_length",
                    "field": path,
                    "message": f"length {len(instance)} > maxLength {schema['maxLength']}",
                }
            )
        if "pattern" in schema and re.search(schema["pattern"], instance) is None:
            errors.append(
                {
                    "code": "pattern_mismatch",
                    "field": path,
                    "message": f"value {instance!r} does not match pattern {schema['pattern']!r}",
                }
            )
        if "not" in schema and isinstance(schema["not"], dict):
            not_pattern = schema["not"].get("pattern")
            if not_pattern and re.search(not_pattern, instance) is not None:
                errors.append(
                    {
                        "code": "forbidden_pattern",
                        "field": path,
                        "message": f"value {instance!r} matched forbidden pattern {not_pattern!r}",
                    }
                )

    if isinstance(instance, dict):
        for req in schema.get("required", []):
            if req not in instance:
                errors.append(
                    {
                        "code": "missing_required",
                        "field": f"{path}.{req}",
                        "message": f"missing required property {req!r}",
                    }
                )
        props = schema.get("properties", {})
        if schema.get("additionalProperties") is False:
            for key in sorted(instance.keys()):
                if key not in props:
                    errors.append(
                        {
                            "code": "additional_property",
                            "field": f"{path}.{key}",
                            "message": f"unknown property {key!r} is disallowed (additionalProperties: false)",
                        }
                    )
        for key, prop_schema in props.items():
            if key in instance:
                errors.extend(
                    validate_against_schema(
                        instance[key], prop_schema, root_schema, f"{path}.{key}"
                    )
                )

    return errors


def validate_manifest_file(manifest_path: Path, schema_path: Path) -> tuple[bool, list[dict[str, str]]]:
    try:
        schema = json.loads(schema_path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        return False, [{"code": "schema_load_error", "field": "$", "message": str(exc)}]

    try:
        raw = manifest_path.read_text(encoding="utf-8")
    except OSError as exc:
        return False, [{"code": "manifest_read_error", "field": "$", "message": str(exc)}]

    try:
        data = json.loads(raw)
    except json.JSONDecodeError as exc:
        return False, [{"code": "invalid_json", "field": "$", "message": str(exc)}]

    errors = validate_against_schema(data, schema)
    if isinstance(data, dict) and isinstance(data.get("direct_socket"), str):
        sock_bytes = len(data["direct_socket"].encode("utf-8"))
        if sock_bytes > 103:
            errors.append(
                {
                    "code": "sun_len_exceeded",
                    "field": "$.direct_socket",
                    "message": f"direct_socket UTF-8 byte length {sock_bytes} exceeds 103 B SUN_LEN",
                }
            )
    return len(errors) == 0, errors


def tree_sha256_manifest(root: Path) -> tuple[str, dict[str, str]]:
    """Compute deterministic POSIX-path SHA-256 manifest for a directory tree."""
    entries: dict[str, str] = {}
    for dirpath, dirnames, filenames in os.walk(root):
        dirnames.sort()
        filenames.sort()
        for name in filenames:
            full = Path(dirpath) / name
            if full.is_symlink():
                raise ValueError(f"symlink found inside {root}: {full}")
            rel = full.relative_to(root).as_posix()
            digest = hashlib.sha256(full.read_bytes()).hexdigest()
            entries[rel] = digest
    canonical = "\n".join(f"{entries[k]}  {k}" for k in sorted(entries.keys())) + "\n"
    overall = hashlib.sha256(canonical.encode("utf-8")).hexdigest()
    return overall, entries


def run_tier1_unit(repo_root: Path) -> dict[str, Any]:
    t0 = time.monotonic()
    schema_path = repo_root / ".owo-spec/schemas/v1/component-manifest.schema.json"
    manifest_path = repo_root / "share/owo/components/engine.json"
    ok, errors = validate_manifest_file(manifest_path, schema_path)
    if ok:
        data = json.loads(manifest_path.read_text(encoding="utf-8"))
        checks = [
            (data.get("service_id") == "engine", "service_id must be 'engine'"),
            (data.get("display_name") == "OwO Engine", "display_name must be 'OwO Engine'"),
            (
                data.get("default_policy_tier") == "read-only",
                "default_policy_tier must be 'read-only'",
            ),
            (
                data.get("purge_metadata", {}).get("runtime_dir") == "engine",
                "purge_metadata.runtime_dir must be 'engine'",
            ),
        ]
        for passed, msg in checks:
            if not passed:
                ok = False
                errors.append({"code": "invariant_violation", "field": "$", "message": msg})
    return {
        "tier": "1-unit",
        "ok": ok,
        "duration_ms": round((time.monotonic() - t0) * 1000, 2),
        "errors": errors,
    }


def run_tier2_integration(repo_root: Path) -> dict[str, Any]:
    t0 = time.monotonic()
    errors: list[dict[str, str]] = []
    with tempfile.TemporaryDirectory(prefix="boot01-clone-") as tmp:
        clone_dir = Path(tmp) / "clone"
        res = subprocess.run(
            ["git", "clone", "--quiet", "--no-hardlinks", str(repo_root), str(clone_dir)],
            capture_output=True,
            text=True,
            check=False,
        )
        if res.returncode != 0:
            return {
                "tier": "2-integration",
                "ok": False,
                "duration_ms": round((time.monotonic() - t0) * 1000, 2),
                "errors": [
                    {
                        "code": "git_clone_failed",
                        "field": "repo",
                        "message": res.stderr.strip() or f"exit {res.returncode}",
                    }
                ],
            }

        required_files = [
            "LICENSE",
            "README.md",
            "CONTRIBUTING.md",
            "SECURITY.md",
            "TRADEMARK.md",
            "AGENTS.md",
            "scripts/sync-spec.sh",
            "share/owo/components/engine.json",
            ".owo-spec/SPEC_VERSION",
            ".owo-spec/CHARTER.md",
            ".owo-spec/products/owo-engine.md",
            ".owo-spec/schemas/v1/component-manifest.schema.json",
            ".owo-spec/policies/security.md",
        ]
        for rel in required_files:
            if not (clone_dir / rel).is_file():
                errors.append(
                    {
                        "code": "missing_file",
                        "field": rel,
                        "message": f"required file missing in fresh clone: {rel}",
                    }
                )

        license_path = clone_dir / "LICENSE"
        if license_path.is_file():
            lic = license_path.read_text(encoding="utf-8")
            if "Apache License" not in lic or "Version 2.0, January 2004" not in lic:
                errors.append(
                    {
                        "code": "license_invalid",
                        "field": "LICENSE",
                        "message": "LICENSE must be Apache-2.0",
                    }
                )

        trademark_path = clone_dir / "TRADEMARK.md"
        if trademark_path.is_file():
            tm = trademark_path.read_text(encoding="utf-8")
            for needle in ("OwO Engine", "owo-gaming", "Model Trademark Guidelines"):
                if needle not in tm:
                    errors.append(
                        {
                            "code": "trademark_missing_clause",
                            "field": "TRADEMARK.md",
                            "message": f"TRADEMARK.md missing required text: {needle!r}",
                        }
                    )

        contributing_path = clone_dir / "CONTRIBUTING.md"
        if contributing_path.is_file():
            contrib = contributing_path.read_text(encoding="utf-8")
            if "Inbound = Outbound" not in contrib:
                errors.append(
                    {
                        "code": "contributing_missing_clause",
                        "field": "CONTRIBUTING.md",
                        "message": "CONTRIBUTING.md missing Inbound = Outbound clause",
                    }
                )

        security_path = clone_dir / "SECURITY.md"
        if security_path.is_file():
            sec = security_path.read_text(encoding="utf-8")
            for needle in ("GitHub Security Advisories", "OwO Engine"):
                if needle not in sec:
                    errors.append(
                        {
                            "code": "security_missing_clause",
                            "field": "SECURITY.md",
                            "message": f"SECURITY.md missing required text: {needle!r}",
                        }
                    )

        agents_path = clone_dir / "AGENTS.md"
        if agents_path.is_file():
            agents = agents_path.read_text(encoding="utf-8")
            if "## Ticket runbook" not in agents and "## Ticket Runbook" not in agents:
                errors.append(
                    {
                        "code": "agents_missing_runbook",
                        "field": "AGENTS.md",
                        "message": "AGENTS.md missing ## Ticket runbook section",
                    }
                )

        spec_version_path = clone_dir / ".owo-spec/SPEC_VERSION"
        if spec_version_path.is_file():
            sv = spec_version_path.read_text(encoding="utf-8").strip()
            if not re.fullmatch(r"[0-9a-f]{40}", sv):
                errors.append(
                    {
                        "code": "invalid_spec_version",
                        "field": ".owo-spec/SPEC_VERSION",
                        "message": f"SPEC_VERSION must be a 40-char git SHA, got {sv!r}",
                    }
                )

        spec_dir_in_clone = clone_dir / ".owo-spec"
        tree_hash = ""
        file_count = 0
        if spec_dir_in_clone.is_dir():
            try:
                tree_hash, entries = tree_sha256_manifest(spec_dir_in_clone)
                file_count = len(entries)
            except ValueError as exc:
                errors.append(
                    {"code": "symlink_violation", "field": ".owo-spec", "message": str(exc)}
                )

        # Ensure worktree and fresh clone share identical .owo-spec/ tree hash
        if (repo_root / ".owo-spec").is_dir() and tree_hash:
            orig_hash, _ = tree_sha256_manifest(repo_root / ".owo-spec")
            if orig_hash != tree_hash:
                errors.append(
                    {
                        "code": "clone_hash_mismatch",
                        "field": ".owo-spec",
                        "message": f"fresh clone .owo-spec hash {tree_hash} != repo {orig_hash}",
                    }
                )

    return {
        "tier": "2-integration",
        "ok": len(errors) == 0,
        "duration_ms": round((time.monotonic() - t0) * 1000, 2),
        "spec_files": file_count,
        "spec_tree_sha256": tree_hash,
        "errors": errors,
    }


def _find_spec_dir(repo_root: Path, explicit: str | None) -> Path | None:
    if explicit:
        p = Path(explicit).expanduser().resolve()
        return p if p.is_dir() else None
    env_dir = os.environ.get("OWO_SPEC_DIR")
    if env_dir:
        p = Path(env_dir).expanduser().resolve()
        if p.is_dir():
            return p
    sibling = (repo_root.parent / "owo-spec").resolve()
    if (sibling / "scripts/sync-spec.sh").is_file():
        return sibling
    return None


def run_tier3_sim(repo_root: Path, spec_dir_arg: str | None) -> dict[str, Any]:
    t0 = time.monotonic()
    errors: list[dict[str, str]] = []
    sync_wrapper = repo_root / "scripts/sync-spec.sh"
    if not sync_wrapper.is_file():
        return {
            "tier": "3-sim",
            "ok": False,
            "duration_ms": round((time.monotonic() - t0) * 1000, 2),
            "errors": [
                {
                    "code": "missing_sync_script",
                    "field": "scripts/sync-spec.sh",
                    "message": "scripts/sync-spec.sh not found",
                }
            ],
        }

    spec_dir = _find_spec_dir(repo_root, spec_dir_arg)
    if spec_dir is None:
        return {
            "tier": "3-sim",
            "ok": False,
            "duration_ms": round((time.monotonic() - t0) * 1000, 2),
            "errors": [
                {
                    "code": "missing_spec_dir",
                    "field": "--spec-dir",
                    "message": "could not locate owo-spec checkout; pass --spec-dir",
                }
            ],
        }

    env = os.environ.copy()
    env["LC_ALL"] = "C"
    env["TZ"] = "UTC"

    # Run deterministic --check twice and compare committed .owo-spec/ hash
    hashes: list[str] = []
    for run_idx in range(2):
        res = subprocess.run(
            ["bash", str(sync_wrapper), "--check", "--spec-dir", str(spec_dir)],
            cwd=str(repo_root),
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )
        if res.returncode != 0:
            errors.append(
                {
                    "code": "sync_check_failed",
                    "field": f"run_{run_idx + 1}",
                    "message": (res.stderr or res.stdout).strip() or f"exit {res.returncode}",
                }
            )
        else:
            h, _ = tree_sha256_manifest(repo_root / ".owo-spec")
            hashes.append(h)

    # Re-sync from scratch into a fresh directory and verify identical tree hash
    resync_hash = ""
    with tempfile.TemporaryDirectory(prefix="boot01-sim-") as tmp:
        sim_target = Path(tmp) / "target"
        sim_target.mkdir()
        res = subprocess.run(
            [
                "bash",
                str(spec_dir / "scripts/sync-spec.sh"),
                "--spec-dir",
                str(spec_dir),
                "--target",
                str(sim_target),
            ],
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )
        if res.returncode != 0:
            errors.append(
                {
                    "code": "resync_failed",
                    "field": "sim_target",
                    "message": (res.stderr or res.stdout).strip() or f"exit {res.returncode}",
                }
            )
        else:
            resync_hash, _ = tree_sha256_manifest(sim_target / ".owo-spec")
            if hashes and resync_hash != hashes[0]:
                errors.append(
                    {
                        "code": "nondeterministic_sync",
                        "field": ".owo-spec",
                        "message": f"re-sync hash {resync_hash} != committed {hashes[0]}",
                    }
                )

    if len(hashes) == 2 and hashes[0] != hashes[1]:
        errors.append(
            {
                "code": "drift_between_checks",
                "field": ".owo-spec",
                "message": f"check run hashes differ: {hashes[0]} != {hashes[1]}",
            }
        )

    return {
        "tier": "3-sim",
        "ok": len(errors) == 0,
        "duration_ms": round((time.monotonic() - t0) * 1000, 2),
        "committed_tree_sha256": hashes[0] if hashes else "",
        "resync_tree_sha256": resync_hash,
        "errors": errors,
    }


def run_tier4_fuzz(repo_root: Path, seed: int = 20261209) -> dict[str, Any]:
    t0 = time.monotonic()
    schema_path = repo_root / ".owo-spec/schemas/v1/component-manifest.schema.json"
    manifest_path = repo_root / "share/owo/components/engine.json"
    ok_base, base_errs = validate_manifest_file(manifest_path, schema_path)
    if not ok_base:
        return {
            "tier": "4-fuzz",
            "ok": False,
            "duration_ms": round((time.monotonic() - t0) * 1000, 2),
            "cases_tested": 0,
            "errors": [
                {
                    "code": "baseline_invalid",
                    "field": "share/owo/components/engine.json",
                    "message": f"baseline manifest invalid: {base_errs}",
                }
            ],
        }

    schema = json.loads(schema_path.read_text(encoding="utf-8"))
    base = json.loads(manifest_path.read_text(encoding="utf-8"))
    rng = random.Random(seed)

    cases: list[tuple[str, Any]] = []

    def add_mut(name: str, mutator: Any) -> None:
        doc = copy.deepcopy(base)
        mutator(doc)
        cases.append((name, doc))

    # 1. Unknown CSP directives / unknown properties (fail-closed additionalProperties: false)
    add_mut("unknown_csp_opt_in_unsafe_eval", lambda d: d.__setitem__("csp_opt_in", ["unsafe-eval"]))
    add_mut("unknown_csp_directive_wildcard", lambda d: d.__setitem__("csp", "default-src *"))
    add_mut(
        "unknown_nested_ui_csp",
        lambda d: d["ui_surface"].__setitem__("csp_opt_in", ["unsafe-inline"]),
    )
    add_mut("unknown_top_level_key", lambda d: d.__setitem__("supports_arbitrary_exec", True))

    # 2. Missing required fields
    for req in (
        "schema_version",
        "service_id",
        "display_name",
        "binary_path",
        "default_policy_tier",
        "purge_metadata",
    ):
        add_mut(f"missing_required_{req}", lambda d, k=req: d.pop(k, None))
    add_mut("missing_purge_runtime_dir", lambda d: d["purge_metadata"].pop("runtime_dir", None))
    for req_ui in ("surface", "title", "description", "bundle_dir"):
        add_mut(f"missing_ui_{req_ui}", lambda d, k=req_ui: d["ui_surface"].pop(k, None))

    # 3. Path traversal in every path field
    traversals = ["../evil", "libexec/../../etc/passwd", "a/../b", "..", "/tmp/../etc/shadow"]
    for idx, payload in enumerate(traversals):
        add_mut(f"traversal_binary_path_{idx}", lambda d, p=payload: d.__setitem__("binary_path", p))
        add_mut(
            f"traversal_direct_socket_{idx}", lambda d, p=payload: d.__setitem__("direct_socket", p)
        )
        add_mut(
            f"traversal_config_schema_{idx}",
            lambda d, p=payload: d.__setitem__("config_schema_path", p),
        )
        add_mut(
            f"traversal_bundle_dir_{idx}",
            lambda d, p=payload: d["ui_surface"].__setitem__("bundle_dir", p),
        )
        add_mut(
            f"traversal_icon_{idx}", lambda d, p=payload: d["ui_surface"].__setitem__("icon", p)
        )

    # 4. Type, enum, pattern, length, and NUL-byte violations
    add_mut("bad_schema_version_2", lambda d: d.__setitem__("schema_version", 2))
    add_mut("bad_schema_version_str", lambda d: d.__setitem__("schema_version", "1"))
    add_mut("bad_policy_tier", lambda d: d.__setitem__("default_policy_tier", "root"))
    add_mut("bad_service_id_upper", lambda d: d.__setitem__("service_id", "Engine"))
    add_mut("bad_service_id_slash", lambda d: d.__setitem__("service_id", "eng/ine"))
    add_mut("bad_config_file_ext", lambda d: d.__setitem__("config_file", "engine.json"))
    add_mut("sun_len_overflow", lambda d: d.__setitem__("direct_socket", "a/" * 55 + "control.sock"))
    add_mut("nul_byte_binary_path", lambda d: d.__setitem__("binary_path", "libexec/owo\x00d"))
    add_mut("bad_cold_start_kind", lambda d: d["cold_start"].__setitem__("kind", "systemd"))
    add_mut("bad_tcc_reset_type", lambda d: d["purge_metadata"].__setitem__("tcc_reset", "false"))

    # 5. Seeded random adversarial mutations (20 cases)
    for i in range(20):
        choice = rng.choice(["extra_key", "bad_type", "traversal", "drop_req"])
        if choice == "extra_key":
            key = f"fuzz_csp_{rng.randint(100, 999)}"
            add_mut(f"rand_{i}_extra_key", lambda d, k=key: d.__setitem__(k, "unsafe-eval"))
        elif choice == "bad_type":
            add_mut(f"rand_{i}_bad_type", lambda d: d.__setitem__("display_name", rng.randint(0, 9)))
        elif choice == "traversal":
            depth = "../" * rng.randint(1, 4)
            add_mut(
                f"rand_{i}_traversal",
                lambda d, p=f"{depth}etc/passwd": d.__setitem__("binary_path", p),
            )
        else:
            drop_k = rng.choice(["service_id", "binary_path", "default_policy_tier"])
            add_mut(f"rand_{i}_drop_{drop_k}", lambda d, k=drop_k: d.pop(k, None))

    failures: list[dict[str, str]] = []
    for name, mutated in cases:
        errs = validate_against_schema(mutated, schema)
        if not errs:
            failures.append(
                {
                    "code": "fuzz_bypass",
                    "field": name,
                    "message": f"malformed mutation {name!r} unexpectedly passed validation",
                }
            )
        else:
            for e in errs:
                if not all(k in e and isinstance(e[k], str) and e[k] for k in ("code", "field", "message")):
                    failures.append(
                        {
                            "code": "unstructured_error",
                            "field": name,
                            "message": f"error missing structured keys: {e!r}",
                        }
                    )

    # Also confirm malformed JSON file fails closed via validate_manifest_file
    with tempfile.TemporaryDirectory(prefix="boot01-fuzz-") as tmp:
        bad_json = Path(tmp) / "broken.json"
        bad_json.write_text('{"schema_version": 1, "service_id": ', encoding="utf-8")
        ok_bad, errs_bad = validate_manifest_file(bad_json, schema_path)
        if ok_bad or not errs_bad or errs_bad[0].get("code") != "invalid_json":
            failures.append(
                {
                    "code": "broken_json_not_rejected",
                    "field": "broken.json",
                    "message": f"expected invalid_json error, got ok={ok_bad} errs={errs_bad}",
                }
            )

    return {
        "tier": "4-fuzz",
        "ok": len(failures) == 0,
        "duration_ms": round((time.monotonic() - t0) * 1000, 2),
        "seed": seed,
        "cases_tested": len(cases) + 1,
        "errors": failures,
    }


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description="BOOT-01 4-Tier Verification Suite (RULE-030)")
    parser.add_argument(
        "--tier",
        choices=("unit", "integration", "sim", "fuzz", "all"),
        default="all",
        help="Verification tier to run (default: all)",
    )
    parser.add_argument(
        "--repo-root",
        default=str(Path(__file__).resolve().parent.parent),
        help="Path to owo-engine repository root",
    )
    parser.add_argument(
        "--spec-dir",
        default=None,
        help="Path to OwO-Workshop/owo-spec checkout (for Tier 3 sync-spec.sh --check)",
    )
    parser.add_argument(
        "--validate-manifest",
        default=None,
        help="Validate a single component manifest JSON file and exit non-zero on error",
    )
    parser.add_argument("--json", action="store_true", help="Emit JSON output")
    args = parser.parse_args(argv)

    repo_root = Path(args.repo_root).resolve()

    if args.validate_manifest is not None:
        schema_path = repo_root / ".owo-spec/schemas/v1/component-manifest.schema.json"
        target = Path(args.validate_manifest)
        ok, errs = validate_manifest_file(target, schema_path)
        payload = {"ok": ok, "path": str(target), "errors": errs}
        print(json.dumps(payload, indent=2))
        return 0 if ok else 1

    results: list[dict[str, Any]] = []
    if args.tier in ("unit", "all"):
        results.append(run_tier1_unit(repo_root))
    if args.tier in ("integration", "all"):
        results.append(run_tier2_integration(repo_root))
    if args.tier in ("sim", "all"):
        results.append(run_tier3_sim(repo_root, args.spec_dir))
    if args.tier in ("fuzz", "all"):
        results.append(run_tier4_fuzz(repo_root))

    all_ok = all(r["ok"] for r in results)
    if args.json:
        print(json.dumps({"ok": all_ok, "tiers": results}, indent=2))
    else:
        for r in results:
            status = "PASS" if r["ok"] else "FAIL"
            extra = ""
            if "cases_tested" in r:
                extra = f" ({r['cases_tested']} fuzz cases)"
            elif "spec_files" in r:
                extra = f" ({r['spec_files']} spec files, sha256={r['spec_tree_sha256'][:12]})"
            elif "committed_tree_sha256" in r and r["committed_tree_sha256"]:
                extra = f" (sha256={r['committed_tree_sha256'][:12]})"
            print(f"[{status}] {r['tier']} in {r['duration_ms']} ms{extra}")
            for err in r["errors"]:
                print(f"  - {err['code']} @ {err['field']}: {err['message']}")
    return 0 if all_ok else 1


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
