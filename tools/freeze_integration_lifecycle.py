#!/usr/bin/env python3
"""Capture lifecycle inputs/results from the explicit, verified historical export.

This optional tool never executes a candidate. Run Python 3.14.8 -I -B with a
disk-backed TMPDIR. Race outcomes are deliberately not fixtures.
"""
import argparse
import base64
from collections import Counter
from contextlib import ExitStack, redirect_stdout
from datetime import datetime
import hashlib
import importlib
import io
import json
import os
from pathlib import Path
import re
import signal
import stat
import subprocess
import sys
import tempfile
import uuid
from unittest.mock import patch

PIN = "a6ab8bfa27a069e21bb6126c1a40f453b5dae252"
MARKER = "${LIFECYCLE_ROOT}"


def encoded(value):
    return (json.dumps(value, ensure_ascii=True, sort_keys=True, indent=2) + "\n").encode("ascii")


def sha(raw):
    return hashlib.sha256(raw).hexdigest()


class Capture:
    def __init__(self, root):
        self.root = root
        self.blobs = {}
        self.rows = []
        self.raw_blob_hashes = {}
        self.races = None
        self.growth = None

    def blob(self, raw):
        # Only the disposable harness root is a path binding. Retain the raw
        # historical digest separately; never substitute candidate bytes.
        original_sha256 = sha(raw)
        raw = raw.replace(str(self.root).encode(), MARKER.encode())
        key = sha(raw)
        self.raw_blob_hashes[key] = original_sha256
        if key not in self.blobs:
            segments, offset = [], 0
            for match in re.finditer(rb"(?P<unit>x)(?P=unit){63,}", raw):
                if match.start() > offset:
                    segments.append({"literal": base64.b64encode(raw[offset:match.start()]).decode()})
                segments.append({"repeat": "eA==", "count": len(match[0])})
                offset = match.end()
            if offset < len(raw):
                segments.append({"literal": base64.b64encode(raw[offset:]).decode()})
            self.blobs[key] = {"bytes": len(raw), "segments": segments}
        return key

    def tree(self, root):
        result = []

        def visit(path):
            info = path.lstat()
            item = {"path": str(path.relative_to(root)), "mode": stat.S_IMODE(info.st_mode)}
            if stat.S_ISDIR(info.st_mode):
                item["kind"] = "directory"
            else:
                assert stat.S_ISREG(info.st_mode), path
                item.update(kind="file", blob=self.blob(path.read_bytes()))
            result.append(item)
            if item["kind"] == "directory":
                for child in sorted(path.iterdir()):
                    visit(child)

        visit(root)
        return result

    def arguments(self, args):
        return [str(arg).replace(str(self.root), MARKER) for arg in args]


def capture(root):
    sys.path[:0] = [str(root / "tests"), str(root)]
    from runner import coven, execution_v2 as v2, task_attempts as v1
    harness = importlib.import_module("_execution_lifecycle_parity")
    counter = iter(range(1, 10**9))
    fixed = datetime.fromisoformat("2026-11-02T01:02:03.123456+00:00")

    class Clock(datetime):
        @classmethod
        def now(cls, tz=None):
            return fixed if tz else fixed.replace(tzinfo=None)

    monitoring = sys.monitoring
    tool = monitoring.PROFILER_ID
    monitoring.use_tool_id(tool, "lifecycle-full-capture")
    state = {"capture": None, "pending": {}, "observations": [], "raw_protocol": []}

    def begin(code, offset):
        frame = sys._getframe(1)
        local = frame.f_locals
        if code is harness.Suite.cli.__code__:
            suite = local["self"]
            if state["capture"] is None:
                state["capture"] = Capture(suite.root)
            result = state["capture"]
            cwd = local["cwd"]
            args = list(map(str, local["args"]))
            selected = []
            for flag in ("--intent", "--document"):
                if flag in args:
                    path = Path(args[args.index(flag) + 1])
                    selected.append({"path": str(path.relative_to(suite.root)),
                                     "blob": result.blob(path.read_bytes()) if path.exists() else None})
            row = {"id": f"{len(result.rows) + 1:03}", "argv": result.arguments(args),
                   "workspace": str(cwd.relative_to(suite.root)), "category": local["category"],
                   "code": local["code"], "mutation": local["mutation"],
                   "profile": local["profile"], "diagnostic": local["diagnostic"],
                   "before": result.tree(cwd), "selected": selected}
            events = cwd / "logs/events.jsonl"
            row["event_before"] = len(events.read_bytes().splitlines()) if events.exists() else 0
            row["caller"] = {"function": frame.f_back.f_code.co_qualname, "line": frame.f_back.f_lineno}
            result.rows.append(row)
            state["pending"][id(frame)] = row
        elif code is harness.races.__code__:
            result = state["capture"]
            result.races = {"template": result.tree(local["template"]),
                            "document": result.blob(local["path"].read_bytes()),
                            "revision": local["rid"],
                            "scenarios": ["CAS", "same-key", "key-conflict", "assignment", "import", "proposal"]}
        elif code is harness.python_cli.__code__:
            # The growth characterization is outside Suite.cli in the original.
            caller = frame.f_back
            if caller.f_code is harness.growth_headroom.__code__:
                result = state["capture"]
                cwd = local["cwd"]
                result.growth = {"argv": result.arguments(local["args"]),
                                 "workspace": str(cwd.relative_to(result.root)),
                                 "before": result.tree(cwd),
                                 "intent": result.blob(Path(local["args"][list(local["args"]).index("--intent") + 1]).read_bytes())}

    def returned(code, offset, value):
        frame = sys._getframe(1)
        local = frame.f_locals
        result = state["capture"]
        if code is harness.Suite.cli.__code__:
            row = state["pending"].pop(id(frame))
            row["after"] = result.tree(local["cwd"])
            row["stdout"] = result.blob(local["out"])
            row["stderr"] = result.blob(local["err"])
            row["raw_stdout_sha256"] = sha(local["out"])
            initial, final = local.get("initial"), local.get("final")
            row["entropy"] = harness.operation_entropy(initial, final) if final is not None else [[], None]
            # Explicit slot paths, not UUID-shaped string substitution.
            slots = []
            if final is not None:
                ids, stamp = row["entropy"]

                def visit(item, path):
                    if isinstance(item, dict):
                        for key, child in item.items():
                            visit(child, path + [key])
                    elif isinstance(item, list):
                        for index, child in enumerate(item):
                            visit(child, path + [index])
                    elif type(item) is str and (item in ids or (
                            stamp is not None and item == stamp and len(path) > 1
                            and path[:2] == ["history", len(final["history"]) - 1]
                            and path[-1] in {"enrolled_at", "prepared_at", "cancelled_at", "proposed_at", "decided_at"})):
                        slots.append({"path": path, "historical": item,
                                      "kind": "uuid" if item in ids else "clock"})

                visit(final, [])
            row["metadata_slots"] = slots
            row["external_metadata"] = []
            if row["code"] == 0 and row["argv"][0] == "init":
                team = v1._json((local["cwd"] / "coven.json").read_bytes())
                row["external_metadata"].append({"file": "coven.json", "path": ["created_at"],
                                                  "historical": team["created_at"], "kind": "clock"})
            if row["code"] == 0 and row["argv"][:2] in (["task", "add"], ["task", "assign"]):
                tasks = v1._json((local["cwd"] / "state/tasks.json").read_bytes())
                for index, task in enumerate(tasks):
                    if task["id"] != row["argv"][3]:
                        continue
                    for key in ("created_at", "updated_at"):
                        if row["argv"][1] == "assign" and key == "created_at":
                            continue
                        if key in task:
                            row["external_metadata"].append({"file": "state/tasks.json", "path": [index, key],
                                                              "historical": task[key], "kind": "clock"})
            events = local["cwd"] / "logs/events.jsonl"
            if row["code"] == 0 and events.exists():
                for index, raw in enumerate(events.read_bytes().splitlines()):
                    if index < row["event_before"]:
                        continue
                    event = v1._json(raw)
                    for key in ("event_id", "ts"):
                        row["external_metadata"].append({"file": "logs/events.jsonl", "path": [index, key],
                                                          "historical": event[key],
                                                          "kind": "uuid-hyphenated" if key == "event_id" else "clock"})
                    for key in ("created_at", "updated_at"):
                        if key in event.get("task", {}):
                            row["external_metadata"].append({"file": "logs/events.jsonl", "path": [index, "task", key],
                                                              "historical": event["task"][key], "kind": "clock"})
            row.pop("event_before")
            if row["code"] == 0 and row["argv"][:2] == ["state", "import-tasks"]:
                marker = v1._json((local["cwd"] / "state/task-authority.json").read_bytes())
                for key in ("workspace_id", "epoch_id"):
                    row["external_metadata"].append({"file": "state/task-authority.json", "path": [key],
                                                      "historical": marker[key], "kind": "uuid"})
        elif code is harness.python_cli.__code__:
            state["raw_protocol"].append({"code": value[0], "stdout_sha256": sha(value[1]), "stderr_sha256": sha(value[2]),
                                          "stdout": result.blob(value[1]), "stderr": result.blob(value[2])})
            if frame.f_back.f_code is harness.growth_headroom.__code__:
                result.growth.update(stdout=result.blob(value[1]), stderr=result.blob(value[2]),
                                     code=value[0], after=result.tree(local["cwd"]))

    codes = [harness.Suite.cli.__code__, harness.races.__code__, harness.python_cli.__code__]
    monitoring.register_callback(tool, monitoring.events.PY_START, begin)
    monitoring.register_callback(tool, monitoring.events.PY_RETURN, returned)
    for code in codes:
        monitoring.set_local_events(tool, code, monitoring.events.PY_START | monitoring.events.PY_RETURN)
    stdout = io.StringIO()
    with ExitStack() as stack:
        stack.enter_context(patch.object(v1.uuid, "uuid4", side_effect=lambda: uuid.UUID(int=next(counter))))
        for module in (v1, v2, coven):
            stack.enter_context(patch.object(module, "datetime", Clock))
        stack.enter_context(patch.object(sys, "argv", ["historical-lifecycle", "--binary", "/not-invoked", "--oracle-only"]))
        stack.enter_context(redirect_stdout(stdout))
        try:
            assert harness.main() == 0, stdout.getvalue()
        finally:
            for code in codes:
                monitoring.set_local_events(tool, code, 0)
            monitoring.free_tool_id(tool)
    result = state["capture"]
    summary = json.loads(stdout.getvalue())
    assert not state["pending"] and len(result.rows) == 127
    assert summary["cases"] == 140 and not summary["failures"]
    return {"schema_version": 1, "historical_commit": PIN, "cases": result.rows,
            "blobs": result.blobs, "races": result.races, "growth": result.growth,
            "summary": summary, "summary_stdout": result.blob(stdout.getvalue().encode("ascii")),
            "raw_protocol": state["raw_protocol"], "historical_root": str(result.root),
            "raw_blob_hashes": result.raw_blob_hashes}


def main():
    def interrupted(number, frame):
        raise SystemExit(128 + number)

    for number in (signal.SIGINT, signal.SIGTERM):
        signal.signal(number, interrupted)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--historical-root", required=True, type=Path)
    parser.add_argument("--capture-child", action="store_true", help=argparse.SUPPRESS)
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args()
    assert sys.version_info[:3] == (3, 14, 8) and sys.flags.isolated and sys.dont_write_bytecode
    project = Path(__file__).resolve().parents[1]
    root = args.historical_root.resolve(strict=True)
    assert not root.is_relative_to(project) and not (root / ".git").exists()
    assert os.environ.get("TMPDIR"), "explicit disk-backed TMPDIR required"
    temporary_root = Path(os.environ["TMPDIR"]).resolve(strict=True)
    assert temporary_root.is_relative_to(Path.home() / ".cache/agent-test-runs")
    assert subprocess.check_output(["stat", "-f", "-c", "%T", str(temporary_root)]).strip() != b"tmpfs"
    space = os.statvfs(temporary_root)
    assert space.f_bavail * space.f_frsize > 256 * 1024**2
    paths = subprocess.check_output(["git", "ls-tree", "-r", "--name-only", PIN, "runner", "src", "tests", "tools"], cwd=project).decode().splitlines()
    paths = [p for p in paths if "__pycache__" not in p and not p.endswith(".pyc")
             and (p.startswith(("runner/", "src/")) or p.endswith((".py", ".rs")))]
    pins = {}
    for path in paths:
        raw = subprocess.check_output(["git", "show", f"{PIN}:{path}"], cwd=project)
        assert (root / path).read_bytes() == raw, path
        pins[path] = sha(raw)
    assert sum(p.startswith("runner/") and p.endswith(".py") for p in pins) == 25
    assert not list(root.rglob("*.pyc"))
    for subtree in ("runner", "tests"):
        assert {str(p.relative_to(root)) for p in (root / subtree).rglob("*.py")} == {
            p for p in pins if p.startswith(subtree + "/") and p.endswith(".py")}
    if args.capture_child:
        sys.stdout.buffer.write(encoded(capture(root)))
        return
    env = {"PATH": "/usr/bin", "LANG": "C.UTF-8", "TMPDIR": os.environ["TMPDIR"]}
    with tempfile.TemporaryDirectory(prefix="lifecycle-capture-", dir=env["TMPDIR"]) as temporary:
        repeats = []
        for index in range(2):
            work = Path(temporary) / str(index)
            work.mkdir()
            child = subprocess.Popen([sys.executable, "-I", "-B", str(Path(__file__).resolve()),
                                      "--historical-root", str(root), "--capture-child"],
                                     cwd=root, env={**env, "TMPDIR": str(work)},
                                     stdout=subprocess.PIPE, stderr=subprocess.PIPE, start_new_session=True)
            try:
                out, err = child.communicate(timeout=1200)
                assert child.returncode == 0 and not err, (child.returncode, err.decode(errors="replace"))
                repeats.append(json.loads(out))
            finally:
                try:
                    os.killpg(child.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                child.wait()
        # Raw path-bearing protocol digests differ between disposable roots.
        raw_bindings = []
        for item in repeats:
            raw_bindings.append({"protocol": item.pop("raw_protocol"), "root": item.pop("historical_root"),
                                 "stdout": [row["raw_stdout_sha256"] for row in item["cases"]],
                                 "blobs": item.pop("raw_blob_hashes")})
            for row in item["cases"]:
                row.pop("raw_stdout_sha256")
        assert repeats[0] == repeats[1], "complete historical capture repeat mismatch"
    payload = encoded(repeats[0])
    provenance = {"schema_version": 1, "historical_commit": PIN, "source_sha256": pins,
                  "capture_tool_sha256": sha(Path(__file__).read_bytes()), "corpus_sha256": sha(payload),
                  "repeats": 2, "complete_capture_byte_equal": True,
                  "case_ids": [row["id"] for row in repeats[0]["cases"]],
                  "metadata_patches": ["uuid.uuid4", "runner.task_attempts.datetime.now",
                                       "runner.execution_v2.datetime.now", "runner.coven.datetime.now"],
                  "interpreter": sys.version, "interpreter_sha256": sha(Path(sys.executable).read_bytes()),
                  "inventory_sha256": sha((project / "tests/retirement/fixtures/integration_execution_inventory.json").read_bytes()),
                  "raw_bindings": raw_bindings,
                  "activity_dispositions": {
                      "oracle-process-races": "Six live native CLI races, with independent libc barriers; native SDK/libc owners in both orders, shared/exclusive exclusion, kill/reap/reacquisition. Historical Python interoperability is historical-only.",
                      "oracle_read_before_mutator": "Two fresh selected-input deletion/refusal checks before known-key replay, with complete no-effect runtime guards; no private mutator mock.",
                      "oracle-growth-characterization": "Full historical Python acceptance is retained, not rerun as a native success. The exact same input is a live native unsupported_execution_escape_capacity refusal with no effects.",
                      "main_flows": "Four fresh native CLI chains supplement every ordered historical CLI contract and complete raw effect comparison."},
                  "race_disposition": "Historical Python interoperability only; native parent uses independent native processes, never frozen winners."}
    directory = project / "tests/retirement/fixtures"
    for name, raw in (("integration_execution_lifecycle.json", payload),
                      ("integration_execution_lifecycle_provenance.json", encoded(provenance))):
        path = directory / name
        if args.check:
            if name.endswith("_provenance.json"):
                previous = json.loads(path.read_bytes())
                assert {k: v for k, v in previous.items() if k != "raw_bindings"} == {
                    k: v for k, v in provenance.items() if k != "raw_bindings"}, name
            else:
                assert path.read_bytes() == raw, name
        else:
            path.write_bytes(raw)


if __name__ == "__main__":
    main()
