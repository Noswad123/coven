#!/usr/bin/env python3
"""Freeze all 120/175 history checks from an explicit a6ab8bf Git archive.

Run with Python 3.14.8 -I -B and disk-backed TMPDIR. No candidate binary is
executed. The original Store/report API is the historical oracle: there is no
Python `execution history` CLI. Refusal diagnostics retain the original native
exception contract, not an invented equality between Python and Rust errors.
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
from types import CodeType
import uuid
from unittest.mock import patch

PIN = "a6ab8bfa27a069e21bb6126c1a40f453b5dae252"
DRIVERS = {"authority": "_execution_parity.py", "v2": "_execution_v2_parity.py"}
COUNTS = {"authority": {"parity": 36, "corruption_refusals": 70, "native_profile_refusals": 14},
          "v2": {"parity": 56, "corruption_refusals": 117, "native_profile_refusals": 2}}


def encoded(value):
    return (json.dumps(value, ensure_ascii=True, sort_keys=True, separators=(",", ":")) + "\n").encode("ascii")


def sha(raw):
    return hashlib.sha256(raw).hexdigest()


class Capture:
    def __init__(self):
        self.blobs, self.nodes, self.trees, self.files = {}, {}, {}, {}
        self.rows, self.pending = [], {}

    def blob(self, raw):
        key = sha(raw)
        if key not in self.blobs:
            # Literal padding grammar, independently expanded and checked below.
            # This is byte compression only: no JSON parsing, digest repair or
            # reconstruction of authority by a candidate implementation.
            pattern = rb"(?P<unit>\\u007f|null,|[\x00xw0\x7f])(?P=unit){63,}"
            segments, offset = [], 0
            for match in re.finditer(pattern, raw):
                if match.start() > offset:
                    segments.append({"literal": base64.b64encode(raw[offset:match.start()]).decode("ascii")})
                unit = match.group("unit")
                segments.append({"repeat": base64.b64encode(unit).decode("ascii"), "count": len(match[0]) // len(unit)})
                offset = match.end()
            if offset < len(raw):
                segments.append({"literal": base64.b64encode(raw[offset:]).decode("ascii")})
            recipe = {"bytes": len(raw), "segments": segments}
            expanded = b"".join(base64.b64decode(segment["literal"]) if "literal" in segment else
                                base64.b64decode(segment["repeat"]) * segment["count"] for segment in segments)
            assert expanded == raw and sha(expanded) == key
            self.blobs[key] = recipe
        return key

    def tree(self, root):
        entries = []

        def visit(path):
            info = path.lstat()
            entry = {"path": str(path.relative_to(root)) if path != root else "",
                     "mode": stat.S_IMODE(info.st_mode)}
            if stat.S_ISLNK(info.st_mode):
                target = os.readlink(path)
                entry.update(kind="symlink", target={"root_relative": target[len(str(root)) + 1:]}
                             if target.startswith(str(root) + "/") else {"literal": target})
            elif stat.S_ISDIR(info.st_mode):
                entry["kind"] = "directory"
            elif stat.S_ISREG(info.st_mode):
                identity = (info.st_dev, info.st_ino, info.st_size, info.st_mtime_ns, info.st_ctime_ns)
                if identity not in self.files:
                    self.files[identity] = self.blob(path.read_bytes())
                entry.update(kind="file", blob=self.files[identity])
            else:
                assert stat.S_ISFIFO(info.st_mode), (path, info.st_mode)
                entry["kind"] = "fifo"
            key = sha(encoded(entry))
            self.nodes[key] = entry
            entries.append(key)
            if entry["kind"] == "directory":
                for child in sorted(path.iterdir()):
                    visit(child)

        visit(root)
        key = sha(encoded(entries))
        self.trees[key] = entries
        return key


def capture(root, family):
    sys.path[:0] = [str(root / "tests"), str(root)]
    sys.set_int_max_str_digits(4300)
    from runner import execution_v2 as v2, task_attempts as v1
    harness = importlib.import_module(Path(DRIVERS[family]).stem)
    result = Capture()
    bindings = {"stderr": {}}
    monitoring = sys.monitoring
    tool = monitoring.PROFILER_ID
    monitoring.use_tool_id(tool, "integration-execution-authority-capture")
    codes = []

    def started(code, offset):
        frame = sys._getframe(1)
        local = frame.f_locals
        workspace = local["workspace"]
        historical_root = local["root"]
        assert set(os.environ) == {"PATH", "LANG", "TMPDIR"}, "capture environment must be complete and clean"
        assert Path(os.environ["TMPDIR"]) == historical_root.parent
        if "root" in bindings:
            assert bindings["root"] == str(historical_root)
        bindings["root"] = str(historical_root)
        profile = local.get("unsupported", local.get("profile", False))
        category = "native_profile_refusals" if profile else "parity" if local["accepted"] else "corruption_refusals"
        row = {"id": f"{len(result.rows) + 1:03}:{workspace.name}", "workspace": str(workspace.relative_to(historical_root)),
               "category": category, "accepted": local["accepted"], "profile": profile,
               "no_python": local["no_python"], "hold_workspace_lock": family == "v2" and workspace.name == "held-lock",
               "argv": ["execution", "history", {"root_relative": str(workspace.relative_to(historical_root))}, "--json"],
               "stdin": result.blob(b""), "cwd": {"root_relative": ""},
               "environment": {"PATH": {"root_relative": "no-programs"} if local["no_python"] else {"literal": "/usr/bin"},
                               "COVEN_MULTIPLEXER": "", "LANG": "C.UTF-8",
                               "TMPDIR": {"fixture_parent_relative": ""}},
               "before": result.tree(historical_root),
               "effects": {"namespace": "unchanged", "bytes": "unchanged", "mode": "unchanged",
                           "inode": "same-runtime-object", "mtime_ns": "unchanged", "absent_files": "remain-absent",
                           "scope": "complete original fixture root, including live symlink evidence and unrelated fixtures"},
               "historical_check": {"exit": 0, "stdout": result.blob(b""), "stderr": result.blob(b"")}}
        if family == "v2" and local["no_python"]:
            row["environment"]["PYTHONPATH"] = {"root_relative": "no-python"}
        result.rows.append(row)
        result.pending[id(frame)] = (row, historical_root)

    def handled(code, offset, error):
        if code not in codes:
            return
        frame = sys._getframe(1)
        row, historical_root = result.pending[id(frame)]
        message = str(error)
        assert "${HISTORICAL_ROOT}" not in message
        bindings["stderr"][row["id"]] = {"bytes": len(message.encode("utf-8")), "sha256": sha(message.encode("utf-8"))}
        occurrences = message.count(str(historical_root))
        row["python_exception"] = {"type": type(error).__name__,
                                   "message": message.replace(str(historical_root), "${HISTORICAL_ROOT}"),
                                   "root_binding_occurrences": occurrences}

    def returned(code, offset, value):
        frame = sys._getframe(1)
        row, historical_root = result.pending.pop(id(frame))
        local = frame.f_locals
        row["native_error_contains"] = local["native_error"]
        row["python_diagnostic_contains"] = local.get("diagnostic")
        if "python_exception" not in row:
            expected = harness.report(local["view"])
            row["python_report_canonical"] = result.blob(v1.canonical(expected))
            row["python_stdout"] = result.blob((json.dumps(expected, ensure_ascii=True) + "\n").encode("ascii"))
            row["python_stderr"] = result.blob(b"")
            row["python_operation"] = "Store.read and original report(view); not a historical CLI route"
        else:
            row["python_stdout"] = result.blob(b"")
            row["python_stderr"] = result.blob(row["python_exception"]["message"].encode("utf-8"))
            row["python_operation"] = "Store.read raised; exception bytes retained, not equated to native diagnostic codes"
        row["native_contract"] = "full-lossless-canonical-report" if row["category"] == "parity" else "nonzero-empty-stdout-original-diagnostic"
        row["sdk_contract"] = "report" if row["category"] == "parity" or row["workspace"] == "over-ascii-output-limit" else "refusal"
        row["after"] = result.tree(historical_root)
        assert row["before"] == row["after"], row["id"]

    def register(code):
        if code.co_name == "check":
            codes.append(code)
            monitoring.set_local_events(tool, code, monitoring.events.PY_START | monitoring.events.PY_RETURN)
        for item in code.co_consts:
            if isinstance(item, CodeType):
                register(item)

    monitoring.register_callback(tool, monitoring.events.PY_START, started)
    monitoring.register_callback(tool, monitoring.events.PY_RETURN, returned)
    monitoring.register_callback(tool, monitoring.events.EXCEPTION_HANDLED, handled)
    monitoring.set_events(tool, monitoring.events.EXCEPTION_HANDLED)
    register(harness.main.__code__)
    counter = iter(range(1, 10**9))
    fixed = datetime.fromisoformat("2026-11-02T01:02:03.123456+00:00")

    class Clock(datetime):
        @classmethod
        def now(cls, tz=None):
            return fixed

    stdout = io.StringIO()
    with ExitStack() as stack:
        stack.enter_context(patch.object(v1.uuid, "uuid4", side_effect=lambda: uuid.UUID(int=next(counter))))
        for module in (v1, v2):
            stack.enter_context(patch.object(module, "datetime", Clock))
        stack.enter_context(redirect_stdout(stdout))
        try:
            harness.main("/not-invoked", True)
        finally:
            monitoring.set_events(tool, 0)
            for code in codes:
                monitoring.set_local_events(tool, code, 0)
            for event in (monitoring.events.PY_START, monitoring.events.PY_RETURN, monitoring.events.EXCEPTION_HANDLED):
                monitoring.register_callback(tool, event, None)
            monitoring.free_tool_id(tool)
    assert not result.pending
    summary = json.loads(stdout.getvalue())
    counts = dict(Counter(row["category"] for row in result.rows))
    assert counts == COUNTS[family], counts
    assert all(summary[key] == count for key, count in counts.items())
    corpus = {"schema_version": 1, "historical_commit": PIN, "family": family, "cases": result.rows,
            "blobs": result.blobs, "nodes": result.nodes, "trees": result.trees, "counts": counts,
            "original_summary_stdout": result.blob(stdout.getvalue().encode("ascii")),
            "metadata_bindings": {"root": "only absolute symlink targets and argv/cwd/environment root-relative descriptors",
                                  "uuid_time": "fixed historical predecessors, no native output normalization",
                                  "inode_mtime": "original metadata equality is enforced on freshly restored runtime objects",
                                  "python_exception_root": "only ${HISTORICAL_ROOT} in historical exception messages; raw roots and byte hashes retained per repeat in provenance"}}
    return {"corpus": corpus, "capture_bindings": bindings}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--historical-root", type=Path, required=True)
    parser.add_argument("--family", choices=DRIVERS, required=True)
    parser.add_argument("--capture-child", action="store_true", help=argparse.SUPPRESS)
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args()
    assert sys.version_info[:3] == (3, 14, 8) and sys.flags.isolated and sys.dont_write_bytecode
    project = Path(__file__).resolve().parents[1]
    root = args.historical_root.resolve(strict=True)
    assert not root.is_relative_to(project) and not (root / ".git").exists()
    assert os.environ.get("TMPDIR"), "verified disk-backed TMPDIR required"
    paths = subprocess.check_output(["git", "ls-tree", "-r", "--name-only", PIN, "runner", "src", "tests", "tools"], cwd=project).decode().splitlines()
    paths = [path for path in paths if "__pycache__" not in path and not path.endswith(".pyc")
             and (path.startswith(("runner/", "src/")) or path.endswith((".py", ".rs")))]
    pins = {}
    for path in paths:
        raw = subprocess.check_output(["git", "show", f"{PIN}:{path}"], cwd=project)
        assert (root / path).read_bytes() == raw, path
        pins[path] = sha(raw)
    assert sum(path.startswith("runner/") and path.endswith(".py") for path in pins) == 25
    assert not list(root.rglob("*.pyc"))
    for subtree in ("runner", "tests"):
        assert {str(path.relative_to(root)) for path in (root / subtree).rglob("*.py")} == {
            path for path in pins if path.startswith(subtree + "/") and path.endswith(".py")}
    if args.capture_child:
        sys.stdout.buffer.write(encoded(capture(root, args.family)))
        return
    env = {"PATH": "/usr/bin", "LANG": "C.UTF-8", "TMPDIR": os.environ["TMPDIR"]}
    with tempfile.TemporaryDirectory(prefix="integration-execution-authority-capture-", dir=env["TMPDIR"]) as temporary:
        repeats = []
        for repeat in range(2):
            work = Path(temporary) / str(repeat)
            work.mkdir()
            child = subprocess.Popen([sys.executable, "-I", "-B", str(Path(__file__).resolve()), "--historical-root", str(root),
                                      "--family", args.family, "--capture-child"], cwd=root, env={**env, "TMPDIR": str(work)},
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
        if repeats[0]["corpus"] != repeats[1]["corpus"]:
            first, second = [repeat["corpus"] for repeat in repeats]
            differences = [(left["id"], {key: [left.get(key), right.get(key)] for key in left.keys() | right.keys()
                            if left.get(key) != right.get(key)}) for left, right in zip(first["cases"], second["cases"])
                           if left != right]
            raise AssertionError(("complete capture repeat mismatch", str(differences[:1])[:6000]))
    payload = encoded(repeats[0]["corpus"])
    corpus = json.loads(payload)
    provenance = {"schema_version": 1, "historical_commit": PIN, "source_sha256": pins, "corpus_sha256": sha(payload),
                  "capture_tool_sha256": sha(Path(__file__).read_bytes()), "case_ids": [row["id"] for row in corpus["cases"]],
                  "counts": corpus["counts"], "repeats": 2, "complete_capture_byte_equal": True,
                  "capture_bindings": [repeat["capture_bindings"] for repeat in repeats],
                  "interpreter": {"version": sys.version, "sha256": sha(Path(sys.executable).read_bytes()), "isolated": True, "bytecode": False},
                  "mocks": "Only uuid.uuid4 and task_attempts/execution_v2 datetime.now metadata. Existing historical business-logic characterizations remain exactly as originally written.",
                  "no_effects": "Original assertions plus complete fixture-root tree equality; runtime enforces inode/mode/mtime and bytes, including evidence outside the selected workspace.",
                  "protocol": "Historical Store/read/report API. No Python history CLI existed. Native output comparison is lossless canonical equality, exactly as original harnesses; refusal diagnostic differences are explicitly retained.",
                  "recipe_proof": "Each file/output byte recipe was independently expanded and checked against literal historical input/output SHA-256; no candidate outputs or candidate constructor used.",
                  "environment": {"PATH": "/usr/bin", "LANG": "C.UTF-8", "TMPDIR": "owned disk-backed per-repeat directory"}}
    provenance["runtime_environment"] = {"PATH": "${ROOT}/no-programs for every native child (stricter than historical default)",
                                         "PYTHONPATH": "${ROOT}/no-python for every native child", "LANG": "C.UTF-8",
                                         "COVEN_MULTIPLEXER": "", "TMPDIR": "${ROOT_PARENT}"}
    base = project / f"tests/retirement/fixtures/integration_execution_{args.family}"
    for suffix, data in ((".json", payload), ("_provenance.json", encoded(provenance))):
        path = Path(str(base) + suffix)
        if args.check:
            if suffix == ".json":
                assert path.read_bytes() == data, path
            else:
                previous = json.loads(path.read_bytes())
                assert {key: value for key, value in previous.items() if key != "capture_bindings"} == {
                    key: value for key, value in provenance.items() if key != "capture_bindings"}, path
        else:
            path.write_bytes(data)
    print(json.dumps({"family": args.family, "cases": len(corpus["cases"]), "counts": corpus["counts"], "corpus_bytes": len(payload),
                      "corpus_sha256": sha(payload), "source_pins": len(pins), "blobs": len(corpus["blobs"]),
                      "nodes": len(corpus["nodes"]), "trees": len(corpus["trees"]), "repeats": 2}))


if __name__ == "__main__":
    def interrupted(signum, _frame):
        raise KeyboardInterrupt(signum)

    signal.signal(signal.SIGTERM, interrupted)
    main()
