#!/usr/bin/env python3
"""Freeze the complete receipt driver from an explicit, verified Git archive.

This is an optional historical evidence tool, not a test dependency. It does not
capture native output or claim to qualify live cross-language writers.
"""

import argparse
import base64
import contextlib
import hashlib
import importlib.util
import io
import json
import os
from pathlib import Path
import shutil
import signal
import stat
import subprocess
import sys
import tarfile
import tempfile

PIN = "a6ab8bfa27a069e21bb6126c1a40f453b5dae252"
DRIVERS = ["action_authority", "baseline_activation", "authority_confirmation",
           "ledger_authority", "ledger_receipts"]
HARNESS = "tests/_receipt_parity.py"


def sha(raw):
    return hashlib.sha256(raw).hexdigest()


def encoded(value):
    return (json.dumps(value, ensure_ascii=True, sort_keys=True, indent=2) + "\n").encode()


def inventory(root):
    entries = []

    def visit(path):
        metadata = path.lstat()
        entry = dict(path=path.relative_to(root).as_posix(), mode=stat.S_IMODE(metadata.st_mode),
                     captured_device=metadata.st_dev, captured_inode=metadata.st_ino,
                     captured_mtime_ns=metadata.st_mtime_ns)
        if stat.S_ISLNK(metadata.st_mode):
            entry.update(kind="symlink", target=os.readlink(path))
        elif stat.S_ISDIR(metadata.st_mode):
            entry.update(kind="directory")
        elif stat.S_ISREG(metadata.st_mode):
            raw = path.read_bytes()
            entry.update(kind="file", base64=base64.b64encode(raw).decode(), sha256=sha(raw))
        elif stat.S_ISFIFO(metadata.st_mode):
            entry.update(kind="fifo")
        else:
            raise AssertionError((path, metadata.st_mode))
        entries.append(entry)
        if entry["kind"] == "directory":
            for child in sorted(path.iterdir()):
                visit(child)

    visit(root)
    return entries


def capture(archive, workspace):
    # This function is entered only in an isolated, clean-environment child,
    # after the parent verified every archived source hash.
    sys.path[:0] = [str(archive), str(archive / "tests")]
    spec = importlib.util.spec_from_file_location("historical_receipts", archive / HARNESS)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    stdout = io.StringIO()
    with contextlib.redirect_stdout(stdout):
        module.main(workspace)
    raw = stdout.getvalue().encode()
    emissions = [json.loads(line) for line in raw.splitlines()]
    assert emissions[-1]["kind"] == "summary"
    cases, summary = emissions[:-1], emissions[-1]
    assert len(cases) == summary["total"] == 95
    assert all(case["kind"] == "case" for case in cases)
    counts = {}
    workspaces = {}
    rows = []
    for ordinal, case in enumerate(cases, 1):
        path = Path(case.pop("path"))
        relative = path.relative_to(workspace).as_posix()
        assert relative not in ("", ".") and ".." not in Path(relative).parts
        if relative not in workspaces:
            workspaces[relative] = inventory(path)
        # The original driver has repeated labels, not unique named case IDs.
        # Pin the original emission ordinal AND every original row field.
        row = dict(id=f"receipt-{ordinal:03d}", workspace=relative, **case)
        row_raw = encoded(row)
        rows.append(dict(id=row["id"], row_base64=base64.b64encode(row_raw).decode(),
                         row_sha256=sha(row_raw)))
        counts[case["status"]] = counts.get(case["status"], 0) + 1
    assert counts == summary["counts"]
    result = dict(schema_version=1, historical_commit=PIN, cases=rows,
                  workspaces={name: dict(inventory_base64=base64.b64encode(encoded(entries)).decode(),
                                         sha256=sha(encoded(entries)))
                              for name, entries in workspaces.items()}, summary=summary,
                  original_stdout_base64=base64.b64encode(raw).decode(),
                  original_stdout_sha256=sha(raw),
                  capture_kind="complete original receipt driver; Python expected values only")
    print(json.dumps(result, ensure_ascii=True, sort_keys=True))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--historical-commit", required=True, choices=[PIN])
    parser.add_argument("--check", action="store_true")
    parser.add_argument("--capture-child", nargs=2, metavar=("ARCHIVE", "WORKSPACE"), help=argparse.SUPPRESS)
    args = parser.parse_args()
    assert sys.version_info[:3] == (3, 14, 8), sys.version
    assert sys.flags.isolated and sys.dont_write_bytecode, "require Python -I -B"
    if args.capture_child:
        capture(*(Path(path) for path in args.capture_child))
        return

    project = Path(__file__).resolve().parents[1]
    destination = project / "tests/retirement/fixtures"
    if args.check:
        corpus_raw = (destination / "integration_authority_receipts.json").read_bytes()
        corpus = json.loads(corpus_raw)
        provenance = json.loads((destination / "integration_authority_receipts_provenance.json").read_bytes())
        assert sha(corpus_raw) == provenance["corpus_sha256"]
        assert corpus["historical_commit"] == provenance["historical_commit"] == PIN
        assert len(corpus["cases"]) == provenance["cases"] == 95
        assert [row["id"] for row in corpus["cases"]] == provenance["row_ids"] == [
            f"receipt-{ordinal:03d}" for ordinal in range(1, 96)]
        for row in corpus["cases"]:
            raw = base64.b64decode(row["row_base64"], validate=True)
            assert sha(raw) == row["row_sha256"] == provenance["row_sha256"][row["id"]]
            assert json.loads(raw)["id"] == row["id"]
        assert provenance["scenario_manifest"] == [
            {key: json.loads(base64.b64decode(row["row_base64"]))[key]
             for key in ("id", "label", "status", "workspace", "key", "fence")}
            for row in corpus["cases"]]
        counts = {}
        originals = [json.loads(line) for line in base64.b64decode(corpus["original_stdout_base64"]).splitlines()]
        assert len(originals) == 96
        for row, original in zip(corpus["cases"], originals[:-1], strict=True):
            value = json.loads(base64.b64decode(row["row_base64"]))
            assert Path(original.pop("path")).name == value["workspace"]
            assert all(encoded(value[key]) == encoded(expected) for key, expected in original.items())
            assert value["canonical"] == json.dumps(value["expected"], sort_keys=True, ensure_ascii=False,
                                                     separators=(",", ":"), allow_nan=False)
            counts[value["status"]] = counts.get(value["status"], 0) + 1
        assert originals[-1] == corpus["summary"]
        assert counts == corpus["summary"]["counts"] == {
            "conflict": 16, "invalid_binding": 38, "invalid_key": 8,
            "no_authority": 2, "read_error": 6, "result": 25}
        for name, workspace in corpus["workspaces"].items():
            raw = base64.b64decode(workspace["inventory_base64"], validate=True)
            assert sha(raw) == workspace["sha256"] == provenance["workspace_sha256"][name]
            for entry in json.loads(raw):
                if entry["kind"] == "file":
                    assert sha(base64.b64decode(entry["base64"], validate=True)) == entry["sha256"]
        assert sha(base64.b64decode(corpus["original_stdout_base64"], validate=True)) == corpus["original_stdout_sha256"]
        for path, digest in provenance["source_sha256"].items():
            original = subprocess.check_output(["git", "show", f"{PIN}:{path}"], cwd=project)
            assert sha(original) == digest, path
        assert sha(Path(__file__).read_bytes()) == provenance["capture_tool_sha256"]
        print("verified: 95 exact receipt row IDs, raw inventories, source pins and capture provenance; no capture executed")
        return
    cache = Path(os.environ.get("XDG_CACHE_HOME", Path.home() / ".cache")) / "agent-test-runs"
    assert cache.is_dir(), cache
    # statfs/df verification is a caller prerequisite; reject the known RAM-backed
    # locations too. Never default TemporaryDirectory to /tmp.
    assert not any(cache.resolve().is_relative_to(path) for path in map(Path, ("/tmp", "/dev/shm")))
    assert shutil.disk_usage(cache).free > 512 * 1024 * 1024

    def interrupted(signum, _frame):
        raise KeyboardInterrupt(f"capture interrupted by signal {signum}")

    signal.signal(signal.SIGINT, interrupted)
    signal.signal(signal.SIGTERM, interrupted)
    # Context teardown is established before export, fixtures or child creation.
    with tempfile.TemporaryDirectory(prefix="integration-authority-", dir=cache) as temporary:
        run = Path(temporary)
        archive = run / "archive"
        archive.mkdir()
        raw_archive = subprocess.check_output(["git", "archive", args.historical_commit], cwd=project)
        with tarfile.open(fileobj=io.BytesIO(raw_archive)) as tar:
            for member in tar:
                if "__pycache__" in Path(member.name).parts or member.name.endswith(".pyc"):
                    continue
                tar.extract(member, archive, filter="data")
        assert not list(archive.rglob("*.pyc"))
        paths = subprocess.check_output(
            ["git", "ls-tree", "-r", "--name-only", PIN, "runner", "tests"], cwd=project
        ).decode().splitlines()
        paths = [path for path in paths if path.endswith(".py") or
                 path in {f"tests/{name}.rs" for name in DRIVERS}]
        pins = {}
        for path in paths:
            original = subprocess.check_output(["git", "show", f"{PIN}:{path}"], cwd=project)
            assert (archive / path).read_bytes() == original, path
            pins[path] = sha(original)
        assert sum(path.startswith("runner/") for path in pins) == 25
        assert HARNESS in pins and "tests/_authority_confirmation.py" in pins
        workspace = run / "workspaces"
        workspace.mkdir()
        env = dict(PATH="/usr/bin", LANG="C.UTF-8", LC_ALL="C.UTF-8", HOME=str(run),
                   TMPDIR=str(run), PYTHONINTMAXSTRDIGITS="4300", COVEN_MULTIPLEXER="")
        stdout = run / "capture.stdout"
        stderr = run / "capture.stderr"
        with stdout.open("wb") as out, stderr.open("wb") as err:
            child = subprocess.Popen(
                [sys.executable, "-I", "-B", str(Path(__file__).resolve()),
                 "--historical-commit", PIN, "--capture-child", str(archive), str(workspace)],
                cwd=archive, env=env, stdout=out, stderr=err, start_new_session=True)
            try:
                status = child.wait(timeout=90)
                assert status == 0, stderr.read_text()
            finally:
                if child.poll() is None:
                    os.killpg(child.pid, signal.SIGKILL)
                child.wait()
        corpus = json.loads(stdout.read_bytes())
        corpus_raw = encoded(corpus)
        provenance = dict(schema_version=1, historical_commit=PIN, source_sha256=pins,
                          archive_kind="explicit git archive; tracked bytecode excluded",
                          interpreter=dict(version=sys.version, sha256=sha(Path(sys.executable).read_bytes()),
                                           isolated=True, bytecode=False),
                          capture_tool_sha256=sha(Path(__file__).read_bytes()),
                          environment={**env, "HOME": "owned run", "TMPDIR": "owned disk-backed run"},
                          metadata_fix="none; original UUIDs and operation times retained",
                          corpus_sha256=sha(corpus_raw), cases=95,
                          row_ids=[row["id"] for row in corpus["cases"]],
                          row_sha256={row["id"]: row["row_sha256"] for row in corpus["cases"]},
                          scenario_manifest=[
                              {key: json.loads(base64.b64decode(row["row_base64"]))[key]
                               for key in ("id", "label", "status", "workspace", "key", "fence")}
                              for row in corpus["cases"]],
                          workspace_sha256={name: entry["sha256"] for name, entry in corpus["workspaces"].items()},
                          filesystem_replay="exact relative namespace, file bytes, symlink text, modes and captured mtimes; fresh inode identities inventoried before SDK calls and protected through reads/lookup/fence",
                          remaining_live_gates=[
                              dict(target="baseline_activation", cases=133, lock_pairs=6,
                                   driver="tests/_baseline_activation.py", converted=False),
                              dict(target="authority_confirmation", cases=95, lock_pairs=6,
                                   driver="tests/_authority_confirmation.py", converted=False),
                              dict(target="action_authority", driver="tests/_action_parity.py",
                                   scope="entire original main including five CLI refusal cases", converted=False),
                              dict(target="ledger_authority", driver="tests/_ledger_parity.py",
                                   scope="entire original main including direct native-only refusal cases", converted=False)],
                          scope="receipts only; other four live gates are not retired")
        for name, raw in [("integration_authority_receipts.json", corpus_raw),
                          ("integration_authority_receipts_provenance.json", encoded(provenance))]:
            path = destination / name
            path.write_bytes(raw)
        print(f"receipts: 95 original rows, {len(corpus['workspaces'])} complete workspace inventories; owned run cleaned on exit")


if __name__ == "__main__":
    main()
