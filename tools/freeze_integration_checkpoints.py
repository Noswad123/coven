#!/usr/bin/env python3
"""Capture both complete pinned checkpoint drivers, never native expectations.

Requires an explicit bytecode-free Git export, Python 3.14.8 -I -B, and an
owned disk-backed output directory. Each original read-only invocation is run
twice on identical inputs; complete streams and OS snapshots must agree.
"""
import argparse
import base64
import contextlib
import hashlib
import importlib.util
import inspect
import io
import json
import os
import re
from pathlib import Path
import shutil
import stat
import subprocess
import sys
import uuid
from unittest.mock import patch

PIN = "a6ab8bfa27a069e21bb6126c1a40f453b5dae252"
DRIVERS = ["tests/_checkpoint_workspace_parity.py", "tests/_checkpoint_guidance_parity.py"]


def sha(raw):
    return hashlib.sha256(raw).hexdigest()


def encode(value):
    return (json.dumps(value, sort_keys=True, ensure_ascii=True, separators=(",", ":")) + "\n").encode()


def b64(raw):
    return base64.b64encode(raw).decode()


def verify(root):
    project = Path(__file__).resolve().parents[1]
    assert not root.is_relative_to(project) and not project.is_relative_to(root)
    assert not (root / ".git").exists() and not list(root.rglob("*.pyc"))
    def git(*args):
        return subprocess.check_output(["git", *args], cwd=project, env={
            "PATH": "/usr/bin:/bin", "GIT_CONFIG_NOSYSTEM": "1",
            "GIT_CONFIG_GLOBAL": "/dev/null", "GIT_OPTIONAL_LOCKS": "0"})
    names = [p for p in git("ls-tree", "-r", "--name-only", PIN, "runner").decode().splitlines() if p.endswith(".py")]
    assert len(names) == 25
    assert sorted(names) == sorted(str(p.relative_to(root)) for p in (root / "runner").rglob("*.py"))
    pins = {}
    for name in [*names, *DRIVERS, "tests/checkpoint_workspace.rs", "tests/checkpoint_guidance.rs"]:
        path = root / name
        assert not any(p.is_symlink() for p in [path, *path.parents])
        raw = git("show", f"{PIN}:{name}")
        assert raw == path.read_bytes(), name
        pins[name] = sha(raw)
    return pins


def capture(archive, run):
    pins = verify(archive)  # Must precede every historical import.
    sys.path[:0] = [str(archive / "tests"), str(archive)]
    import _checkpoint_workspace_parity as workspace
    import _checkpoint_guidance_parity as guidance
    from runner import coven, actions, task_ledger
    blobs, inventories, suites = {}, {}, {}
    root = run / "scenario-root"

    def blob(raw):
        identity = sha(raw)
        if identity not in blobs:
            parts = []
            # Exact byte recipes for original padding and blank-line boundaries.
            at = 0
            for match in re.finditer(rb" {64,}|\n{64,}", raw):
                if match.start() > at:
                    parts.append(dict(literal=b64(raw[at:match.start()])))
                parts.append(dict(repeat=b64(raw[match.start():match.start() + 1]), count=match.end() - match.start()))
                at = match.end()
            if at < len(raw):
                parts.append(dict(literal=b64(raw[at:])))
            blobs[identity] = dict(length=len(raw), parts=parts)
        return identity

    def inventory():
        entries = []
        def visit(path):
            info = path.lstat()
            entry = dict(path=b64(os.fsencode(path.relative_to(root))), mode=stat.S_IMODE(info.st_mode),
                         device=str(info.st_dev), inode=str(info.st_ino), mtime_ns=str(info.st_mtime_ns),
                         uid=info.st_uid, gid=info.st_gid, nlink=info.st_nlink)
            if stat.S_ISLNK(info.st_mode):
                entry.update(kind="symlink", target=b64(os.fsencode(os.readlink(path))))
            elif stat.S_ISDIR(info.st_mode):
                entry["kind"] = "directory"
            elif stat.S_ISFIFO(info.st_mode):
                entry["kind"] = "fifo"
            else:
                assert stat.S_ISREG(info.st_mode)
                entry.update(kind="file", blob=blob(path.read_bytes()))
            entries.append(entry)
            if entry["kind"] == "directory":
                for child in sorted(path.iterdir(), key=os.fsencode):
                    visit(child)
        visit(root)
        identity = sha(encode(entries))
        inventories[identity] = entries
        return identity

    @contextlib.contextmanager
    def temporary(*args, **kwargs):
        assert not args and kwargs["prefix"].startswith("checkpoint-")
        root.mkdir(mode=0o700)
        try:
            yield str(root)
        finally:
            shutil.rmtree(root)

    sequence = iter(range(1, 10000))
    def identity():
        return uuid.UUID(f"00000000-0000-4000-8000-{next(sequence):012x}")

    original_invoke = workspace.invoke
    rows = []
    permission_inventory = None

    def record(args, cwd, env, **kwargs):
        frame = inspect.currentframe().f_back
        local = frame.f_locals
        denied = kwargs.get("capture_permission_error", False)
        name = "permission-denied-marker-cwd-selection" if denied else local["name"]
        if len(rows) % 50 == 0:
            print(f"capture {suite} {len(rows)} {name}", file=sys.stderr, flush=True)
        before = permission_inventory if denied else inventory()
        first = original_invoke(args, cwd, env, **kwargs)
        second = original_invoke(args, cwd, env, **kwargs)
        assert first == second, (name, "repeat historical streams differ")
        if not denied:
            assert inventory() == before, (name, "historical metadata/bytes effects")
        profile = local.get("profile")
        parser = local.get("parser", False)
        ok = local.get("ok", True)
        help_output = local.get("help_output", False)
        native_code = 2 if parser else 1 if profile or not ok else 0
        if suite == "workspace" and not ok and not parser and not profile and not local.get("code"):
            native_code = -1  # Original workspace assertion: any nonzero exit.
        if denied:
            native_code = 1
        error = "invalid_workspace_toml" if denied else profile or local.get("native_error") or local.get("code")
        raw_out = first[1].encode("utf-8", "surrogateescape")
        raw_err = first[2].encode("utf-8", "surrogateescape")
        expected = raw_out
        if suite == "workspace" and native_code == 0 and not help_output:
            value = json.loads(first[1])
            compact = "\n" not in first[1].rstrip("\n")
            expected = ((json.dumps(value, ensure_ascii=True, separators=(",", ":")) if compact else
                         json.dumps(value, ensure_ascii=True, indent=2)) + "\n").encode("ascii")
        rows.append(dict(id=name, argv=[b64(os.fsencode(a)) for a in args], cwd=b64(os.fsencode(cwd)),
            environment={k: env[k] for k in ("HOME", "COVEN_MULTIPLEXER") if k in env},
            inventory=before, after_inventory=before, permission=denied,
            reference=dict(code=first[0], stdout=blob(raw_out), stderr=blob(raw_err)),
            native=dict(code=native_code, stdout=blob(expected if native_code == 0 else b""), error=error,
                        parser=parser, help=help_output, profile=profile),
            no_internal=local.get("no_internal", False) or help_output,
            category="permission_probe_cases" if denied else "profile_refusals" if profile else "help_success" if help_output else
                     "parser_refusals" if parser else "parity_success" if ok else "parity_fatal",
            original_line=frame.f_lineno, repeat_equal=True))
        return first

    original_snapshot = workspace.snapshot

    def observed_snapshot(path):
        nonlocal permission_inventory
        frame = inspect.currentframe().f_back
        if frame.f_code.co_filename == str(archive / DRIVERS[0]):
            if frame.f_lineno == 708:
                permission_inventory = inventory()
            elif frame.f_lineno == 290:
                local = frame.f_locals
                before = inventory()
                rows.append(dict(id="unsupported-mutation", argv=[b64(os.fsencode(a)) for a in local["args"]],
                    cwd=b64(os.fsencode(local["w"])), environment={"HOME": str(root), "COVEN_MULTIPLEXER": ""},
                    inventory=before, after_inventory=before, permission=False, reference=None,
                    native=dict(code=2, stdout=blob(b""), error=None, parser=True, help=False, profile=None),
                    no_internal=False, category="parser_refusals", original_line=290, repeat_equal=True))
        return original_snapshot(path)

    def audit(event, args):
        if event in {"subprocess.Popen", "os.system", "socket.__new__"}:
            raise AssertionError(("historical capture attempted external effect", event))
    sys.addaudithook(audit)
    with patch.object(workspace.tempfile, "TemporaryDirectory", temporary), \
         patch.object(workspace, "invoke", record), patch.object(guidance, "invoke", record), \
         patch.object(workspace, "snapshot", observed_snapshot), \
         patch.object(coven, "now", lambda: "2026-10-24T12:00:00+00:00"), \
         patch.object(uuid, "uuid4", identity):
        for suite, module in (("workspace", workspace), ("guidance", guidance)):
            rows = []
            output = io.StringIO()
            with contextlib.redirect_stdout(output):
                module.main(oracle_only=True)
            summary = json.loads(output.getvalue())
            print(json.dumps(dict(suite=suite, summary=summary)), file=sys.stderr, flush=True)
            assert len(rows) == summary["cases"], (suite, len(rows), summary)
            counts = {}
            for row in rows:
                counts[row["category"]] = counts.get(row["category"], 0) + 1
            for key, value in counts.items():
                assert summary["counts"][key] == value, (suite, key, value, summary)
            suites[suite] = dict(cases=rows, summary=summary, original_stdout=blob(output.getvalue().encode()),
                                 ids=[row["id"] for row in rows])
    return dict(schema_version=1, historical_commit=PIN, captured_root=str(root), source_sha256=pins,
                suites=suites, blobs=blobs, inventories=inventories)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--historical-root", type=Path, required=True)
    parser.add_argument("--output-root", type=Path, required=True)
    args = parser.parse_args()
    assert sys.version_info[:3] == (3, 14, 8) and sys.flags.isolated and sys.dont_write_bytecode
    assert sys.get_int_max_str_digits() == 4300
    assert set(os.environ) == {"PATH", "HOME", "LANG", "LC_ALL", "TMPDIR"}
    assert os.environ["PATH"] == "/usr/bin:/bin"
    assert os.environ["LANG"] == os.environ["LC_ALL"] == "C.UTF-8"
    archive, run = args.historical_root.resolve(strict=True), args.output_root.resolve(strict=True)
    cache = Path.home() / ".cache/agent-test-runs"
    assert run != cache and run.is_relative_to(cache.resolve(strict=True))
    assert Path(os.environ["TMPDIR"]).resolve(strict=True).is_relative_to(run)
    corpus = capture(archive, run)
    raw = encode(corpus)
    proof = dict(schema_version=1, historical_commit=PIN, corpus_sha256=sha(raw),
        capture_tool_sha256=sha(Path(__file__).read_bytes()), source_sha256=corpus["source_sha256"],
        interpreter=dict(version=sys.version, sha256=sha(Path(sys.executable).read_bytes()), isolated=True, bytecode=False),
        repeat_capture_equal=True, repeat_policy="Every historical invoke runs twice against identical complete input state before the original assertions continue.",
        metadata_fixes=["runner.coven.now", "uuid.uuid4 (all original metadata callers)"],
        environment={**dict(os.environ), "TMPDIR": "<owned disk-backed run>/tmp"},
        dynamic_bindings=["argv/cwd/HOME and absolute symlink targets: captured root prefix only",
                          "Action control/bundle typed root/device/inode triples: original captured device/inode identifies the reconstructed directory, preserving deliberate root mismatches",
                          "Action plan root/command path spellings: captured root prefix only",
                          "Action manifest/control SHA-256: recomputed independently from rebound captured canonical protocol bytes; never from actual native outputs",
                          "Checkpoint documents, decision IDs, scope/snapshot revisions, raw bigints, signed zero and all non-action file bytes remain literal",
                          "Expected stdout only: guidance review/suggested paths and action metadata/digests; embedded checkpoint content is protected verbatim. Actual stdout is never normalized"],
        business_logic_patches=[],
        row_sha256={suite: [sha(encode(row)) for row in data["cases"]] for suite, data in corpus["suites"].items()},
        inventory_sha256={key: sha(encode(value)) for key, value in corpus["inventories"].items()},
        manifests={suite: dict(ids=data["ids"], summary=data["summary"]) for suite, data in corpus["suites"].items()},
        dispositions=["Live Python interoperability is historical-only; native held-lock probes use independent libc flock.",
                      "unsupported-mutation is the original native-only parser/no-effects guard, not an executed Python mutation.",
                      "Permission probe retains original ordinary-user/privileged skip policy."])
    for name, content in (("integration_tasks_checkpoints.json", raw),
                          ("integration_tasks_checkpoints_provenance.json", encode(proof))):
        (run / name).write_bytes(content)
        print(json.dumps(dict(file=name, bytes=len(content), sha256=sha(content))))


if __name__ == "__main__":
    main()
