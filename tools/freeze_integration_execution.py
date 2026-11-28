#!/usr/bin/env python3
"""Capture the executed historical integration inventory, NOT native goldens.

Requires an explicit `git archive a6ab8bfa27a069e21bb6126c1a40f453b5dae252`
export without bytecode, Python 3.14.8 -I -B, and disk-backed TMPDIR. The five
original gates remain authoritative. This inventory does not retire any gate,
freeze race outcomes, or qualify Python private seams as native coverage.
"""

import argparse
from contextlib import ExitStack, redirect_stdout
from datetime import datetime
import hashlib
import importlib
import inspect
import io
import json
import os
from pathlib import Path
import signal
import subprocess
import sys
import tempfile
from types import CodeType
import uuid
from unittest.mock import patch


PIN = "a6ab8bfa27a069e21bb6126c1a40f453b5dae252"
DRIVERS = (
    "_execution_parity.py",
    "_execution_v2_parity.py",
    "_execution_inspection_parity.py",
    "_execution_maintenance_parity.py",
    "_execution_lifecycle_parity.py",
)
DEST = "tests/retirement/fixtures/integration_execution_inventory.json"


def sha(raw):
    return hashlib.sha256(raw).hexdigest()


def encoded(value):
    return (json.dumps(value, ensure_ascii=True, sort_keys=True, indent=2) + "\n").encode()


def observe(root, driver):
    """Observe actual calls; never replace a producer, reducer, CLI or assertion."""
    sys.path[:0] = [str(root / "tests"), str(root)]
    sys.set_int_max_str_digits(4300)
    from runner import coven, execution_v2 as v2, task_attempts as v1

    calls, pending = [], {}
    files = {str(root / "tests" / name) for name in DRIVERS}

    def argument(value):
        if isinstance(value, (str, Path)):
            text = str(value)
            # Argument identity only. Opaque output hashes below are never rewritten.
            temporary = os.environ["TMPDIR"]
            if text.startswith(temporary + "/"):
                relative = text[len(temporary) + 1:].split("/", 1)
                return {"temporary_root": relative[0], "relative": relative[1] if len(relative) == 2 else ""}
            if text.startswith(str(root) + "/"):
                return {"historical_relative": text[len(str(root)) + 1:]}
            return text
        if isinstance(value, (list, tuple)):
            return [argument(item) for item in value]
        if value is None or isinstance(value, (bool, int, float)):
            return value
        raise TypeError(type(value))

    def profile(frame, event, result):
        source = frame.f_code.co_filename
        function = frame.f_code.co_name
        if source not in files:
            return
        local = frame.f_locals
        if event == "call" and function in ("check", "cli"):
            row = {"ordinal": len(calls) + 1, "source": Path(source).name,
                   "function": frame.f_code.co_qualname, "line": frame.f_code.co_firstlineno}
            caller = frame.f_back
            if caller.f_code.co_filename in files:
                row["caller"] = {"source": Path(caller.f_code.co_filename).name,
                                 "function": caller.f_code.co_qualname, "line": caller.f_lineno}
            # Lifecycle has no named cases. Preserve its actual ordinal and argv,
            # rather than inventing legacy names or conflating it with Suite.check.
            for key in ("name", "category", "code", "accepted", "unsupported", "profile",
                        "diagnostic", "native_error", "effect", "creates_lock", "mutation", "no_python"):
                if key in local:
                    row[key] = argument(local[key])
            for key in ("args", "workspace", "cwd"):
                if key in local:
                    row[key] = argument(local[key])
            calls.append(row)
            pending[id(frame)] = row
        elif event == "return" and id(frame) in pending:
            pending.pop(id(frame))["returned"] = True
        elif event == "return" and function == "python_cli":
            # These are independent historical protocol bytes, not candidate output.
            # Hash-only evidence is intentionally not a reconstructible native fixture.
            if isinstance(result, tuple) and len(result) == 3:
                code, out, err = result
                if calls:
                    calls[-1].setdefault("historical_protocol_observations", []).append({
                        "code": code, "stdout_bytes": len(out), "stdout_sha256": sha(out),
                        "stderr_bytes": len(err), "stderr_sha256": sha(err),
                    })

    ids = iter(range(1, 10**9))
    fixed = datetime.fromisoformat("2026-11-02T01:02:03.123456+00:00")

    class Clock(datetime):
        @classmethod
        def now(cls, tz=None):
            return fixed if tz is not None else fixed.replace(tzinfo=None)

    harness = importlib.import_module(Path(driver).stem)
    monitoring = sys.monitoring
    tool_id = monitoring.PROFILER_ID
    monitoring.use_tool_id(tool_id, "integration-execution-inventory")

    def started(code, offset):
        profile(sys._getframe(1), "call", None)

    def returned(code, offset, result):
        profile(sys._getframe(1), "return", result)

    monitoring.register_callback(tool_id, monitoring.events.PY_START, started)
    monitoring.register_callback(tool_id, monitoring.events.PY_RETURN, returned)
    monitored = set()

    def register(code):
        if code in monitored:
            return
        monitored.add(code)
        if code.co_name in ("check", "cli", "python_cli"):
            monitoring.set_local_events(tool_id, code, monitoring.events.PY_START | monitoring.events.PY_RETURN)
        for constant in code.co_consts:
            if isinstance(constant, CodeType):
                register(constant)

    for imported in list(sys.modules.values()):
        if getattr(imported, "__file__", None) not in files:
            continue
        for value in vars(imported).values():
            if inspect.isfunction(value):
                register(value.__code__)
            elif inspect.isclass(value):
                for method in vars(value).values():
                    if inspect.isfunction(method):
                        register(method.__code__)

    output = io.StringIO()
    with ExitStack() as stack:
        stack.enter_context(patch.object(v1.uuid, "uuid4", side_effect=lambda: uuid.UUID(int=next(ids))))
        for module in (v1, v2, coven):
            stack.enter_context(patch.object(module, "datetime", Clock))
        stack.enter_context(redirect_stdout(output))
        stack.enter_context(patch.object(sys, "argv", [str(root / "tests" / driver), "--binary", "/not-invoked", "--oracle-only"]))
        try:
            try:
                result = harness.main("/not-invoked", True) if driver in DRIVERS[:2] else harness.main()
                assert result in (None, 0), (driver, result, output.getvalue())
            except SystemExit as error:
                if error.code not in (None, 0):
                    raise RuntimeError((driver, error.code, output.getvalue())) from error
        finally:
            for code in monitored:
                monitoring.set_local_events(tool_id, code, 0)
            monitoring.register_callback(tool_id, monitoring.events.PY_START, None)
            monitoring.register_callback(tool_id, monitoring.events.PY_RETURN, None)
            monitoring.free_tool_id(tool_id)
    summary_raw = output.getvalue().encode("ascii")
    summary = json.loads(summary_raw)
    assert not summary.get("failures"), summary
    assert all(row.get("returned") for row in calls), driver
    return {"driver": driver, "calls": calls, "summary": summary,
            "summary_stdout_sha256": sha(summary_raw), "summary_stdout_bytes": len(summary_raw),
            "disposition": "historical characterization only; original native/Python gate remains active"}


def control_flow(capture):
    def identity(value):
        if isinstance(value, dict):
            return {key: "<temporary-root>" if key == "temporary_root" else identity(item)
                    for key, item in value.items() if key != "historical_protocol_observations"}
        if isinstance(value, list):
            return [identity(item) for item in value]
        return value

    rows = identity(capture["calls"])
    return {"driver": capture["driver"], "calls": rows, "summary": capture["summary"]}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--historical-root", required=True, type=Path)
    parser.add_argument("--output", type=Path, help="existing parent required; default is the owned inventory fixture")
    parser.add_argument("--check", action="store_true")
    parser.add_argument("--observe", choices=DRIVERS, help=argparse.SUPPRESS)
    args = parser.parse_args()
    assert sys.version_info[:3] == (3, 14, 8) and sys.flags.isolated and sys.dont_write_bytecode
    project = Path(__file__).resolve().parents[1]
    root = args.historical_root.resolve(strict=True)
    assert root != project and not root.is_relative_to(project) and not (root / ".git").exists()
    assert os.environ.get("TMPDIR"), "explicit verified disk-backed TMPDIR required"
    paths = subprocess.check_output(["git", "ls-tree", "-r", "--name-only", PIN,
                                    "runner", "src", "tests", "tools"], cwd=project).decode().splitlines()
    # Pin all native protocol sources and test/helper sources, not just imports
    # encountered by one low-case example. Nothing is imported before this audit.
    paths = [path for path in paths if "__pycache__" not in path and not path.endswith(".pyc")
             and (path.startswith("runner/") or path.startswith("src/")
                  or path.endswith((".py", ".rs")))]
    pins = {}
    for path in paths:
        raw = subprocess.check_output(["git", "show", f"{PIN}:{path}"], cwd=project)
        assert (root / path).read_bytes() == raw, f"historical source mismatch: {path}"
        pins[path] = sha(raw)
    assert sum(path.startswith("runner/") and path.endswith(".py") for path in pins) == 25
    assert not list(root.rglob("*.pyc")), "historical export must not contain bytecode"
    # Prevent an unpinned helper shadowing a pinned module.
    for subtree in ("runner", "tests"):
        assert {str(path.relative_to(root)) for path in (root / subtree).rglob("*.py")} == {
            path for path in pins if path.startswith(subtree + "/") and path.endswith(".py")}

    if args.observe:
        print(json.dumps(observe(root, args.observe), ensure_ascii=True))
        return

    env = {"PATH": "/usr/bin", "LANG": "C.UTF-8", "TMPDIR": os.environ["TMPDIR"]}
    captures = []
    with tempfile.TemporaryDirectory(prefix="integration-execution-capture-", dir=env["TMPDIR"]) as temporary:
        for driver in DRIVERS:
            repeats = []
            for repeat in range(2):
                work = Path(temporary) / f"{driver}-{repeat}"
                work.mkdir()
                child_env = {**env, "TMPDIR": str(work)}
                command = [sys.executable, "-I", "-B", str(Path(__file__).resolve()),
                           "--historical-root", str(root), "--observe", driver]
                child = subprocess.Popen(command, cwd=root, env=child_env, stdout=subprocess.PIPE,
                                         stderr=subprocess.PIPE, start_new_session=True)
                try:
                    out, err = child.communicate(timeout=1200)
                    assert child.returncode == 0 and not err, (driver, child.returncode, err.decode(errors="replace"))
                    repeats.append(json.loads(out))
                finally:
                    try:
                        os.killpg(child.pid, signal.SIGKILL)
                    except ProcessLookupError:
                        pass
                    child.wait()
            first_flow, second_flow = map(control_flow, repeats)
            if first_flow != second_flow:
                differences = [(first, second) for first, second in zip(first_flow["calls"], second_flow["calls"])
                               if first != second]
                raise AssertionError((driver, "control-flow mismatch", str(differences[:1])[:4000],
                                      first_flow["summary"], second_flow["summary"]))
            captures.append({"driver": driver, "control_flow_sha256": sha(encoded(control_flow(repeats[0]))),
                             "repeats": repeats})
            print(json.dumps({"captured": driver, "calls": len(repeats[0]["calls"]),
                              "summary": repeats[0]["summary"]}), flush=True)
    corpus = {"schema_version": 1, "historical_commit": PIN, "source_sha256": pins,
              "capture_tool_sha256": sha(Path(__file__).read_bytes()),
              "interpreter": {"version": sys.version, "executable_sha256": sha(Path(sys.executable).read_bytes()),
                              "isolated": True, "bytecode": False},
              "metadata_mocks": {"uuid4": "incrementing 32 lowercase hex from 1, in-process only",
                                 "datetime.now": "2026-11-02T01:02:03.123456+00:00; task_attempts/execution_v2/coven only"},
              "repeat_contract": "exact call identities/categories and original summaries; raw protocol hashes retained separately, never path-normalized",
              "captures": captures, "native_retirement_credit": False,
              "remaining": ["all five native parent-driver conversions", "reconstructible input/output corpus with full effect inventories",
                            "independent expected-protocol metadata bindings", "native CLI/OS contenders at runtime",
                            "historical-only disposition for private Python seams", "native parent validation gate"]}
    payload = encoded(corpus)
    destination = args.output or project / DEST
    if args.check:
        previous = json.loads(destination.read_bytes())
        for key in ("historical_commit", "source_sha256", "capture_tool_sha256", "interpreter", "metadata_mocks"):
            assert previous[key] == corpus[key], key
        assert [item["control_flow_sha256"] for item in previous["captures"]] == [item["control_flow_sha256"] for item in captures]
    else:
        destination.write_bytes(payload)
    print(json.dumps({"inventory_sha256": sha(payload), "native_retirement_credit": False,
                      "source_pins": len(pins), "drivers": [{"driver": item["driver"],
                      "observed_calls": len(item["repeats"][0]["calls"]),
                      "summary": item["repeats"][0]["summary"],
                      "control_flow_sha256": item["control_flow_sha256"]} for item in captures]}))


if __name__ == "__main__":
    def interrupted(signum, _frame):
        raise KeyboardInterrupt(signum)

    signal.signal(signal.SIGTERM, interrupted)
    main()
