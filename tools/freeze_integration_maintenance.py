#!/usr/bin/env python3
"""Capture maintenance from an explicitly verified, bytecode-free pinned archive.

No native executable is consulted. Run Python 3.14.8 -I -B with disk-backed TMPDIR.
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
import shutil
import stat
import subprocess
import sys
import tempfile
from types import CodeType
import uuid
from unittest.mock import patch

PIN = "a6ab8bfa27a069e21bb6126c1a40f453b5dae252"
DRIVER = "_execution_maintenance_parity.py"


def sha(raw):
    return hashlib.sha256(raw).hexdigest()


def encoded(value):
    return (json.dumps(value, ensure_ascii=True, sort_keys=True, separators=(",", ":")) + "\n").encode("ascii")


class Capture:
    def __init__(self):
        self.blobs, self.trees, self.nodes = {}, {}, {}
        self.rows, self.activities, self.pending = [], [], {}

    def blob(self, raw):
        key = sha(raw)
        if key not in self.blobs:
            segments, offset = [], 0
            for match in re.finditer(rb"(?P<unit>\\u007f|null,|[xw0\x00])(?P=unit){63,}", raw):
                if offset < match.start():
                    segments.append({"literal": base64.b64encode(raw[offset:match.start()]).decode()})
                unit = match.group("unit")
                segments.append({"repeat": base64.b64encode(unit).decode(), "count": len(match[0]) // len(unit)})
                offset = match.end()
            if offset < len(raw):
                segments.append({"literal": base64.b64encode(raw[offset:]).decode()})
            assert b"".join(base64.b64decode(s["literal"]) if "literal" in s else base64.b64decode(s["repeat"]) * s["count"] for s in segments) == raw
            self.blobs[key] = {"bytes": len(raw), "segments": segments}
        return key

    def tree(self, root, suite_root):
        entries = []

        def visit(path):
            info = path.lstat()
            node = {"path": str(path.relative_to(root)) if path != root else "", "mode": stat.S_IMODE(info.st_mode)}
            if stat.S_ISDIR(info.st_mode):
                node["kind"] = "directory"
            elif stat.S_ISREG(info.st_mode):
                node.update(kind="file", blob=self.blob(path.read_bytes()))
            elif stat.S_ISLNK(info.st_mode):
                target = os.readlink(path)
                node.update(kind="symlink", target=target.replace(str(suite_root), "${SUITE_ROOT}"))
            else:
                assert stat.S_ISFIFO(info.st_mode)
                node["kind"] = "fifo"
            key = sha(encoded(node))
            self.nodes[key] = node
            entries.append(key)
            if node["kind"] == "directory":
                for child in sorted(path.iterdir()):
                    visit(child)
        visit(root)
        key = sha(encoded(entries))
        self.trees[key] = entries
        return key

    def template(self, raw, replacements):
        """Bind only JSON string leaves selected by complete structural paths."""
        text = raw.decode("utf-8")
        spans = []
        decoder = json.JSONDecoder()

        def parse(offset, path):
            while text[offset].isspace():
                offset += 1
            if text[offset] == '{':
                offset += 1
                while True:
                    while text[offset].isspace():
                        offset += 1
                    if text[offset] == '}':
                        return offset + 1
                    key, offset = decoder.raw_decode(text, offset)
                    while text[offset].isspace() or text[offset] == ':':
                        offset += 1
                    offset = parse(offset, path + [key])
                    while text[offset].isspace():
                        offset += 1
                    if text[offset] == ',':
                        offset += 1
            elif text[offset] == '[':
                offset += 1
                index = 0
                while True:
                    while text[offset].isspace():
                        offset += 1
                    if text[offset] == ']':
                        return offset + 1
                    offset = parse(offset, path + [index])
                    index += 1
                    while text[offset].isspace():
                        offset += 1
                    if text[offset] == ',':
                        offset += 1
            else:
                value, end = decoder.raw_decode(text, offset)
                for expected_path, expected_value, slot in replacements:
                    if path == expected_path:
                        assert isinstance(value, str) and value == expected_value, (path, value)
                        spans.append((len(text[:offset + 1].encode()), len(text[:end - 1].encode()), slot, path))
                return end
        parse(0, [])
        assert len(spans) == len(replacements), (spans, replacements)
        parts, offset = [], 0
        for start, end, slot, path in sorted(spans):
            parts.append({"blob": self.blob(raw[offset:start])})
            parts.append({"slot": slot, "path": path})
            offset = end
        parts.append({"blob": self.blob(raw[offset:])})
        return parts


def capture(root):
    sys.path[:0] = [str(root / "tests"), str(root)]
    harness = importlib.import_module(Path(DRIVER).stem)
    historical_history = importlib.import_module("_execution_parity")
    from runner import coven, task_attempts as v1, execution_v2 as v2
    result = Capture()
    monitoring = sys.monitoring
    tool = monitoring.PROFILER_ID
    monitoring.use_tool_id(tool, "maintenance-capture")
    active = []
    codes = []
    fault_codes = []
    auxiliary = {}

    def report_template(workspace, effect):
        view = v1.Store(workspace).read()
        report = historical_history.report(view)
        attempt = effect["attempt_id"]
        key = next(key for key, receipt in view.receipts.items() if receipt["effect"].get("cancel_id") == effect["cancel_id"])
        paths = [["attempts", attempt, "transitions", len(report["attempts"][attempt]["transitions"]) - 1],
                 ["receipts", key, "effect"], ["receipts", key, "result", "transition"]]
        replacements = [(path + [field], effect[field], slot) for path in paths
                        for field, slot in (("cancel_id", "cancel_id"), ("cancelled_at", "cancelled_at"))]
        replacements.append((["revision"], view.revision, "revision"))
        raw = v1.canonical(report)
        return result.template(raw, replacements)

    def started(code, _offset):
        frame = sys._getframe(1)
        local = frame.f_locals
        if code == harness.python_cli.__code__ and not active:
            cwd = local["cwd"]
            auxiliary[id(frame)] = {"before": result.tree(cwd, cwd.parent),
                                    "caller": frame.f_back.f_code.co_qualname,
                                    "caller_line": frame.f_back.f_lineno}
        elif code in fault_codes:
            suite = local["s"]
            row = {"id": local["name"], "kind": "historical-only", "category": "oracle_private_fault_contracts",
                   "disposition": "Original private Python characterization executed; not native fault proof. Native owner fault source tests remain.",
                   "before": result.tree(suite.root, suite.root)}
            result.activities.append(row)
            result.pending[id(frame)] = (row, suite.root, suite.root)
        elif code == harness.Suite.check.__code__:
            suite, cwd = local["self"], local["cwd"]
            row = {key: local[key] for key in ("name", "code", "category", "effect", "contains", "profile", "creates_lock", "native_contains")}
            row.update(kind="cli", id=local["name"], workspace=str(cwd.relative_to(suite.root)),
                       argv=[str(arg).replace(str(suite.root), "${SUITE_ROOT}") for arg in local["args"]],
                       before=result.tree(cwd, suite.root), protocols=[])
            result.rows.append(row)
            result.activities.append({"id": row["id"], "kind": "cli", "category": "native_profile_refusals" if row["profile"] else row["category"]})
            result.pending[id(frame)] = (row, cwd, suite.root)
            active.append(row)
        elif code == coven.main.__code__ and frame.f_back.f_code == harness.cross_workflow.__code__:
            parent = frame.f_back.f_locals
            suite, cwd = parent["s"], parent["root"]
            row = {"id": "workflow/" + parent["name"], "kind": "workflow", "workspace": str(cwd.relative_to(suite.root)),
                   "argv": [str(arg).replace(str(suite.root), "${SUITE_ROOT}") for arg in parent["command"]],
                   "before": result.tree(cwd, suite.root), "category": "cross_workflow", "effect": "tasks", "code": 0, "profile": None,
                   "creates_lock": False, "native_contains": None, "protocols": []}
            result.rows.append(row)
            result.activities.append({"id": row["id"], "kind": "workflow", "category": "cross_workflow"})
            result.pending[id(frame)] = (row, cwd, suite.root)
        elif code in (harness.races.__code__, harness.process_death.__code__):
            suite, template = local["s"], local["template"]
            tree = result.tree(template, suite.root)
            labels = [local["label"] + "/" + scenario for scenario in ("CAS", "same-key", "key-conflict", "add", "assign", "import")] if code == harness.races.__code__ else ["owner-death"]
            for label in labels:
                result.activities.append({"id": "runtime/" + label, "kind": "race" if code == harness.races.__code__ else "death",
                                          "category": "oracle_cli_races" if code == harness.races.__code__ else "lock_process_death",
                                          "before": tree, "attempt": local.get("attempt"), "revision": v1.Store(template).read().revision})

    def returned(code, _offset, value):
        frame = sys._getframe(1)
        if code == harness.python_cli.__code__:
            local = frame.f_locals
            protocol = {"code": value[0], "stdout": result.blob(value[1]), "stderr": result.blob(value[2])}
            if active:
                active[-1]["protocols"].append(protocol)
            else:
                # Private faults retain every actual call/result/effect, not a native fault claim.
                cwd = local["cwd"]
                protocol.update(argv=[str(arg) for arg in local["args"]], after=result.tree(cwd, cwd.parent))
                protocol.update(auxiliary.pop(id(frame)))
                if frame.f_back.f_code == harness.cross_workflow.__code__:
                    suite = frame.f_back.f_locals["s"]
                    row = result.rows[-1]
                    assert row["id"] == "workflow/" + frame.f_back.f_locals["name"]
                    row["retry"] = {"argv": [str(arg).replace(str(suite.root), "${SUITE_ROOT}") for arg in local["args"]],
                                    "code": value[0], "stdout": protocol["stdout"], "stderr": protocol["stderr"]}
                result.activities.append({"id": "historical-protocol/" + str(len(result.activities)), "kind": "fault-protocol", "protocol": protocol})
        if id(frame) in result.pending:
            row, cwd, suite_root = result.pending.pop(id(frame))
            row["after"] = result.tree(cwd, suite_root)
            if row["kind"] == "historical-only":
                return
            if row["kind"] == "cli":
                assert active.pop() is row
                assert len(row["protocols"]) == 1
                row["stdout"] = row["protocols"][0]["stdout"]
                row["stderr"] = row["protocols"][0]["stderr"]
                raw = result.blobs[row["stdout"]]
                # The original check validates presentation and all inode effects.
                if row["effect"] == "cancel" and row["code"] == 0:
                    control = (cwd / v1.CONTROL).read_bytes()
                    document = v1._json(control)
                    index = len(document["history"]) - 1
                    effect = document["history"][-1]["effect"]
                    slots = [( ["history", index, "effect", field], effect[field], slot) for field, slot in (("cancel_id", "cancel_id"), ("cancelled_at", "cancelled_at"))]
                    slots += [(["history", index, "result", "transition", field], effect[field], slot) for field, slot in (("cancel_id", "cancel_id"), ("cancelled_at", "cancelled_at"))]
                    row["control_template"] = result.template(control, slots)
                    out = next_protocol(row, result, "stdout")
                    expected = json.loads(out)
                    row["stdout_template"] = result.template(out, [(["result", "transition", field], effect[field], slot) for field, slot in (("cancel_id", "cancel_id"), ("cancelled_at", "cancelled_at"))] + [(["delivery", "current_revision"], expected["delivery"]["current_revision"], "revision")])
                    row["revision_prefix"] = expected["delivery"]["current_revision"].rsplit(":", 1)[0] + ":"
                    row["report_template"] = report_template(cwd, effect)
                elif row["effect"] == "archive" and row["code"] == 0:
                    out = next_protocol(row, result, "stdout")
                    expected = json.loads(out)
                    row["archive_name"] = Path(expected["archive_path"]).name
                    row["stdout_template"] = result.template(out, [(["archive_path"], expected["archive_path"], "archive_path")])
            else:
                parent = frame.f_back.f_locals
                row["stdout"] = result.blob(parent["out"].getvalue().encode())
                row["stderr"] = result.blob(parent["err"].getvalue().encode())
                row["history"] = result.blob(v1.canonical(historical_history.report(v1.Store(cwd).read())))

    def register(code):
        if code not in codes:
            codes.append(code)
            monitoring.set_local_events(tool, code, monitoring.events.PY_START | monitoring.events.PY_RETURN)
    for function in (harness.Suite.check, harness.python_cli, coven.main, harness.races, harness.process_death):
        register(function.__code__)
    for item in harness.oracle_faults.__code__.co_consts:
        if isinstance(item, CodeType) and item.co_name == "check":
            fault_codes.append(item)
            register(item)
    monitoring.register_callback(tool, monitoring.events.PY_START, started)
    monitoring.register_callback(tool, monitoring.events.PY_RETURN, returned)
    ids = iter(range(1, 10**9))
    fixed = datetime.fromisoformat("2026-11-02T01:02:03.123456+00:00")

    class Clock(datetime):
        @classmethod
        def now(cls, tz=None):
            return fixed if tz is not None else fixed.replace(tzinfo=None)
    output = io.StringIO()
    with ExitStack() as stack:
        temporary = Path(os.environ["TMPDIR"]) / "historical-suite"
        assert not temporary.exists()
        temporary.mkdir()
        stack.callback(shutil.rmtree, temporary)
        suite = harness.Suite(temporary, "/not-invoked", True)
        stack.enter_context(patch.object(v1.uuid, "uuid4", side_effect=lambda: uuid.UUID(int=next(ids))))
        for module in (v1, v2, coven):
            stack.enter_context(patch.object(module, "datetime", Clock))
        stack.enter_context(redirect_stdout(output))
        try:
            harness.run(suite)
        finally:
            for code in codes:
                monitoring.set_local_events(tool, code, 0)
            monitoring.register_callback(tool, monitoring.events.PY_START, None)
            monitoring.register_callback(tool, monitoring.events.PY_RETURN, None)
            monitoring.free_tool_id(tool)
        assert not suite.failures, suite.failures
        assert len(suite.names) == 210 and sum(suite.counts.values()) == 229, suite.counts
        summary = {"cases": 229, "cli_cases": 210, "categories": dict(suite.counts)}
        # Independent serial specifications for each possible runtime winning
        # order. These are not recorded race outcomes: the native parent must
        # still contend, select its actual winner, and prove the CAS/receipt rules.
        for activity in result.activities:
            if activity["kind"] != "race":
                continue
            _, label, scenario = activity["id"].split("/")
            activity["variants"] = []
            for winner in range(2):
                workspace = suite.fresh(f"capture-{label}-{scenario}-{winner}", suite.root / label)
                key = "shared" if scenario in ("same-key", "key-conflict") else "native" if scenario == "CAS" and winner == 1 else "python"
                reason = "changed" if scenario == "key-conflict" and winner == 1 else "  exact \u03bb \U0001f98a  "
                args = harness.cancel_args(workspace, activity["attempt"], activity["revision"], key, reason) + ["--json"]
                code, out, err = harness.python_cli(args, workspace)
                assert code == 0 and not err
                control = (workspace / v1.CONTROL).read_bytes()
                value = v1._json(control)
                index = len(value["history"]) - 1
                effect = value["history"][-1]["effect"]
                replacements = [(["history", index, part, *tail, field], effect[field], slot)
                                for part, tail in (("effect", []), ("result", ["transition"]))
                                for field, slot in (("cancel_id", "cancel_id"), ("cancelled_at", "cancelled_at"))]
                activity["variants"].append({"control": result.blob(control), "stdout": result.blob(out),
                                             "control_template": result.template(control, replacements),
                                             "report_template": report_template(workspace, effect),
                                             "revision_prefix": json.loads(out)["delivery"]["current_revision"].rsplit(":", 1)[0] + ":"})
        original_stdout = io.StringIO()
        with patch.object(sys, "argv", [str(root / "tests" / DRIVER), "--binary", "/not-invoked", "--oracle-only"]), redirect_stdout(original_stdout):
            assert not harness.main()
        original_summary = json.loads(original_stdout.getvalue())
        assert {key: original_summary[key] for key in summary} == summary
        assert not original_summary["failures"]
    assert not result.pending and not active and not auxiliary
    return {"schema_version": 1, "historical_commit": PIN, "rows": result.rows, "activities": result.activities,
            "blobs": result.blobs, "nodes": result.nodes, "trees": result.trees, "summary": summary,
            "original_summary_stdout": result.blob(original_stdout.getvalue().encode("ascii"))}


def next_protocol(row, result, stream):
    recipe = result.blobs[row[stream]]
    return b"".join(base64.b64decode(s["literal"]) if "literal" in s else base64.b64decode(s["repeat"]) * s["count"] for s in recipe["segments"])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--historical-root", type=Path, required=True)
    parser.add_argument("--capture-child", action="store_true")
    args = parser.parse_args()
    assert sys.version_info[:3] == (3, 14, 8) and sys.flags.isolated and sys.dont_write_bytecode
    project = Path(__file__).resolve().parents[1]
    root = args.historical_root.resolve(strict=True)
    assert not root.is_relative_to(project) and not (root / ".git").exists()
    assert os.environ.get("TMPDIR") and not list(root.rglob("*.pyc"))
    paths = subprocess.check_output(["git", "ls-tree", "-r", "--name-only", PIN, "runner", "src", "tests", "tools"], cwd=project).decode().splitlines()
    pins = {}
    for path in paths:
        if path.endswith((".py", ".rs")) and "__pycache__" not in path:
            raw = subprocess.check_output(["git", "show", f"{PIN}:{path}"], cwd=project)
            assert (root / path).read_bytes() == raw, path
            pins[path] = sha(raw)
    assert sum(path.startswith("runner/") and path.endswith(".py") for path in pins) == 25
    for subtree in ("runner", "tests"):
        assert {str(path.relative_to(root)) for path in (root / subtree).rglob("*.py")} == {path for path in pins if path.startswith(subtree + "/") and path.endswith(".py")}
    if args.capture_child:
        sys.stdout.buffer.write(encoded(capture(root)))
        return
    repeats = []
    with tempfile.TemporaryDirectory(prefix="maintenance-repeat-") as temporary:
        work = Path(temporary) / "capture"
        work.mkdir()
        for repeat in range(2):
            child = subprocess.Popen([sys.executable, "-I", "-B", str(Path(__file__).resolve()), "--historical-root", str(root), "--capture-child"],
                                     cwd=root, env={"PATH": "/usr/bin", "LANG": "C.UTF-8", "TMPDIR": str(work)}, stdout=subprocess.PIPE, stderr=subprocess.PIPE, start_new_session=True)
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
    # Private protocols retain literal historical roots separately, never used as native expectations.
    for corpus in repeats:
        faults = [row for row in corpus["activities"] if row["kind"] == "fault-protocol"]
        corpus["fault_protocols"] = faults
        corpus["activities"] = [row for row in corpus["activities"] if row["kind"] != "fault-protocol"]
    assert repeats[0] == repeats[1], "complete independent capture must repeat exactly"
    corpus = repeats[0]
    inventory_raw = (project / "tests/retirement/fixtures/integration_execution_inventory.json").read_bytes()
    assert sha(inventory_raw) == "98a4599ae62da6d3c3a5cb0f08b052abc3b3a6886096130632e8b229257ec98f"
    original = next(row for row in json.loads(inventory_raw)["captures"] if row["driver"] == DRIVER)
    observed = original["repeats"][0]["calls"]
    assert len(observed) == 213
    assert [row["name"] for row in observed if row["function"] == "Suite.check"] == [row["id"] for row in corpus["rows"] if row["kind"] == "cli"]
    assert len(corpus["activities"]) == 229
    manifest = {"schema_version": 1, "historical_commit": PIN, "inventory_sha256": sha(inventory_raw),
                "original_observed_calls": [{key: row[key] for key in ("ordinal", "name", "function", "line", "caller") if key in row} for row in observed],
                "activities": [{key: row[key] for key in ("id", "kind", "category", "disposition") if key in row} for row in corpus["activities"]],
                "summary": corpus["summary"],
                "uncounted_guards": ["complete original snapshot namespace, kind, raw bytes, mode and unchanged-object inode/mtime", "atomic control replacement with preserved mode and persistent lock inode", "canonical raw persisted control and independently reconstructed revision", "complete native replay of captured receipt/history/extension bytes", "archive entire nested evidence tree including unsafe symlink and raw non-JSON bytes without following links", "full receipt retry and binding-conflict behavior including v1-to-v2 legacy retry", "source independence despite poisoned or absent marker/config/tasks/roster/lead/checkpoint/runtime", "original parser precedence, no-state and new-lock timing", "four original resource refusals with full retained evidence", "no output, receipt, attempt or task change while independent OS lock blocks both native contenders", "each real race exercised with each contender winning; CAS/receipt outcomes verified at runtime", "exclusive and shared independent OS lock owner kill, reap, native reacquisition and unchanged authority"],
                "native_fault_prerequisites": ["src/execution/recovery/tests.rs", "src/execution/confirmation/tests.rs", "src/execution/mutation/tests.rs", "src/execution/mutation/capacity/tests.rs", "src/execution/mutation/delivery.rs"]}
    manifest_raw = encoded(manifest)
    payload = encoded(corpus)
    provenance = {"schema_version": 1, "historical_commit": PIN, "corpus_sha256": sha(payload), "source_sha256": pins,
                  "capture_tool_sha256": sha(Path(__file__).read_bytes()), "repeats": 2, "complete_capture_byte_equal": True,
                  "manifest_sha256": sha(manifest_raw),
                  "row_ids": [row["id"] for row in corpus["rows"]], "summary": corpus["summary"],
                  "interpreter": sys.version, "interpreter_sha256": sha(Path(sys.executable).read_bytes()),
                  "metadata_patch_targets": ["uuid.uuid4", "runner.task_attempts.datetime", "runner.execution_v2.datetime", "runner.coven.datetime"],
                  "fault_disposition": "Original three private characterizations historical-only; native fault source tests remain prerequisites. No native fault injection claimed.",
                  "interoperability_disposition": "Historical Python CLI interoperability only. Runtime uses native CLI and independent OS flock contenders, both orders; no current Python qualification."}
    base = project / "tests/retirement/fixtures"
    (base / "integration_execution_maintenance.json").write_bytes(payload)
    (base / "integration_execution_maintenance_provenance.json").write_bytes(encoded(provenance))
    (base / "integration_execution_maintenance_manifest.json").write_bytes(manifest_raw)
    print(json.dumps({"rows": len(corpus["rows"]), "summary": corpus["summary"], "corpus_sha256": sha(payload)}))


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, lambda signum, frame: (_ for _ in ()).throw(KeyboardInterrupt(signum)))
    main()
