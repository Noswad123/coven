#!/usr/bin/env python3
"""Complete task-writer reference capture; no candidate executable is accepted.

The original 262 callbacks execute, including historical contention. Only their
deterministic inputs, serial protocol references and assertion contracts are
frozen. Current races/ordered queues are executed by the native Rust parent.
"""
import argparse
import ast
import base64
from collections import Counter
import contextlib
from datetime import datetime
import hashlib
import importlib.util
import io
import itertools
import json
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import tarfile
import tempfile
from unittest.mock import patch
import uuid

PIN = "a6ab8bfa27a069e21bb6126c1a40f453b5dae252"
TOKEN = "__INTEGRATION_WORKSPACE_RUN__"
EXCLUDED = {"mixed-race", "prepare-lock", "queued-import", "native-source-profile", "native-argument-profile"}


def sha(raw):
    return hashlib.sha256(raw).hexdigest()


def encoded(value):
    return (json.dumps(value, sort_keys=True, ensure_ascii=True, allow_nan=False, indent=2) + "\n").encode()


def load(path, name):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def capture(archive, root, common):
    sys.path[:0] = [str(archive), str(archive / "tests")]
    m = load(archive / "tests/_task_writer_parity.py", "historical_task_writers")
    evidence = common.Evidence(root)
    original_python, original_candidate = m.python, m.Suite.candidate
    original_success, original_reject, original_run = m.Suite.success, m.Suite.reject, m.Suite.run
    original_fixture = m.Suite.fixture
    rows, cases, guards = [], [], []
    current, inside, last_workspace = None, False, None
    identity_serial, clock_serial = 0, 0

    def identity():
        nonlocal identity_serial
        identity_serial += 1
        return uuid.UUID(int=(4 << 76) | (2 << 62) | identity_serial)

    def clock():
        nonlocal clock_serial
        clock_serial += 1
        return f"2003-01-01T00:00:00.{clock_serial:06d}+00:00"

    def location(store):
        relative = str(store.workspace.relative_to(root))
        return dict(root=str(store.workspace), device=1, inode=int(sha(relative.encode())[:12], 16))

    class Clock(datetime):
        @classmethod
        def now(cls, timezone=None):
            return cls.fromisoformat(clock())

    def view(workspace):
        try:
            selected = m.task_ledger.LedgerStore(workspace).read()
            if selected:
                return dict(workspace_id=selected.workspace_id, epoch_id=selected.epoch_id,
                            sequence=selected.sequence, revision=selected.revision,
                            tasks=evidence.blob(m.task_ledger._canonical(selected.tasks)))
        except (OSError, ValueError, m.storage.StorageError):
            pass
        return None

    def tasks(workspace):
        try:
            selected = m.task_ledger.LedgerStore(workspace).read()
            value = selected.tasks if selected else json.loads((workspace / "state/tasks.json").read_bytes())
            return value if isinstance(value, list) else []
        except (OSError, ValueError, m.storage.StorageError):
            return []

    def observed(args, workspace, invoke, scope):
        before = m.files(workspace)
        initial = evidence.tree(workspace)
        old_tasks, before_view = tasks(workspace), view(workspace)
        result = invoke()
        after = m.files(workspace)
        new_tasks = tasks(workspace)
        metadata = []

        def slot(old, kind, source, **fields):
            assert isinstance(old, str)
            if kind == "clock":
                assert m.STAMP.fullmatch(old)
            else:
                m.uuid4(old, kind == "hex_uuid")
            if not any(v["old"] == old for v in metadata):
                metadata.append(dict(old=old, kind=kind, source=source, **fields))

        previous = {t["id"]: t for t in old_tasks if isinstance(t, dict) and "id" in t}
        for task in new_tasks:
            for field in ("created_at", "updated_at"):
                if field in task and task.get(field) != previous.get(task["id"], {}).get(field):
                    slot(task[field], "clock", "task", task_id=task["id"], field=field)
        old_events = before.get("logs/events.jsonl", (None, None, b""))[2]
        new_events = after.get("logs/events.jsonl", (None, None, b""))[2]
        if new_events != old_events:
            assert new_events.startswith(old_events)
            first = len(old_events.splitlines())
            for index, line in enumerate(new_events[len(old_events):].splitlines(), first):
                event = json.loads(line)
                slot(event["event_id"], "uuid", "event", index=index, field="event_id")
                slot(event["ts"], "clock", "event", index=index, field="ts")
                if "mutation_id" in event:
                    slot(event["mutation_id"], "hex_uuid" if "epoch_id" in event else "uuid", "event", index=index, field="mutation_id")
        for name in sorted(set(after) - set(before)):
            if name.endswith(".frame") and "/task-ledger/" in "/" + name:
                payload = m.task_ledger._payload(after[name][2])
                if "result" in payload:
                    slot(payload["result"]["mutation_id"], "hex_uuid", "frame", path=name, field="mutation_id")
        # No newly bound UUID/clock is allowed in the original semantic input.
        for value in metadata:
            assert all(value["old"].encode() not in item[2] for item in before.values() if item[0] == "file"), value
        transition = {}
        for name, item in after.items():
            old = before.get(name)
            inode_index = 3 if item[0] in ("file", "link") else 2
            transition[name] = dict(inode_same=old is not None and old[inode_index] == item[inode_index],
                                    mtime_same=old is not None and item[0] == "file" and old[4] == item[4])
        row = dict(id=f"{current['id']}/operation-{len(current['operations']) + 1}", scenario=current["id"],
                   scope=scope, argv=[evidence.text(a) for a in args], cwd=evidence.text(workspace),
                   home=evidence.text(os.environ["HOME"]), input=initial, output=evidence.tree(workspace),
                   before_view=before_view, after_view=view(workspace), metadata=metadata,
                   code=result[0], stdout=evidence.blob(result[1].encode()), stderr=evidence.blob(result[2].encode()),
                   transition=transition, semantic=None, parser=False, lock_allowed=False, safe_human=False)
        rows.append(row)
        current["operations"].append(row["id"])
        return result

    def candidate(suite, args, cwd):
        nonlocal inside
        if current["category"] in EXCLUDED:
            return original_python(args, cwd)
        inside = True
        try:
            return observed(args, cwd, lambda: original_python(args, cwd), "candidate")
        finally:
            inside = False

    def python(args, cwd):
        caller = sys._getframe(1)
        if (current and current["category"] not in EXCLUDED and not inside and Path(cwd).name.startswith("case-")
                and list(map(str, args[:2])) in (["task", "add"], ["task", "assign"])
                and caller.f_code.co_name not in ("reject", "listing") and caller.f_lineno != 632):
            return observed(args, cwd, lambda: original_python(args, cwd), "historical-peer-now-native")
        return original_python(args, cwd)

    def success(suite, workspace, backend, action, args, **kwargs):
        start = len(rows)
        result = original_success(suite, workspace, backend, action, args, **kwargs)
        assert len(rows) > start
        rows[start].update(backend=backend, action=action, safe_human=kwargs.get("safe_human", False))
        return result

    def reject(suite, workspace, args, semantic=None, parser=False, lock_allowed=False):
        start = len(rows)
        result = original_reject(suite, workspace, args, semantic, parser, lock_allowed)
        assert len(rows) == start + 1
        rows[-1].update(semantic=semantic, parser=parser, lock_allowed=lock_allowed)
        return result

    def fixture(suite, backend="snapshot"):
        nonlocal last_workspace
        last_workspace = original_fixture(suite, backend)
        return last_workspace

    def spawn(command, cwd):
        command = list(command)
        original_args = command[3:] if len(command) > 2 and command[1] == "-c" else command[1:]
        if current and current["category"] in EXCLUDED:
            auxiliary = current.setdefault("auxiliary", {})
            if "input" not in auxiliary:
                auxiliary.update(input=evidence.tree(last_workspace), cwd=evidence.text(last_workspace), commands=[])
            auxiliary["commands"].append([dict(bytes=base64.b64encode(a.replace(str(root).encode(), TOKEN.encode())).decode()) if isinstance(a, bytes)
                                            else dict(text=evidence.text(a)) for a in original_args])
            if "--intent" in original_args:
                path = Path(original_args[original_args.index("--intent") + 1])
                auxiliary["intent"] = dict(path=evidence.text(path), blob=evidence.blob(path.read_bytes()))
        if len(command) > 2 and command[1] == "-c":
            code = f"import sys;sys.path.insert(0,{str(archive)!r});" + command[2]
            command = [command[0], "-I", "-B", "-c", code, *command[3:]]
        child = subprocess.Popen(command, cwd=cwd, env=m.ENV, stdin=subprocess.PIPE,
                                 stdout=subprocess.PIPE, stderr=subprocess.PIPE, start_new_session=False)
        m.CHILDREN.add(child)
        return child

    def finish(child, timeout=8):
        try:
            out, err = child.communicate(timeout=timeout)
            if current and current["category"] == "native-argument-profile":
                current["auxiliary"]["reference"] = dict(code=child.returncode, stdout=evidence.blob(out), stderr=evidence.blob(err))
            return child.returncode, out.decode(), err.decode()
        finally:
            if child.poll() is None:
                child.kill()
                child.communicate(timeout=3)
            m.CHILDREN.discard(child)

    def stop(children):
        for child in tuple(children):
            if child.poll() is None:
                child.kill()
            child.communicate(timeout=3)
            m.CHILDREN.discard(child)

    def run(suite, category, label, callback):
        nonlocal current
        current = dict(id=f"{category}/{label}", category=category, label=label, operations=[])
        cases.append(current)
        original_run(suite, category, label, callback)
        if category in ("native-source-profile", "native-argument-profile"):
            auxiliary = current.setdefault("auxiliary", {})
            auxiliary.update(input=evidence.tree(last_workspace), cwd=evidence.text(last_workspace))
            if category == "native-source-profile":
                auxiliary["commands"] = [[dict(text=evidence.text(a)) for a in suite.args(last_workspace, "snapshot", "add", ["Profile blocked"])]]
                auxiliary["python_admitted_records"] = len(m.storage.read_jsonl(last_workspace / "logs/events.jsonl"))
        current = None

    m.Suite.candidate, m.python, m.Suite.success, m.Suite.reject = candidate, python, success, reject
    m.Suite.fixture, m.Suite.run, m.spawn, m.finish, m.stop_children = fixture, run, spawn, finish, stop
    try:
        with patch.object(m.coven, "now", side_effect=clock), patch.object(uuid, "uuid4", side_effect=identity), \
                patch.object(m.actions.ActionStore, "location", location), patch.object(m.task_attempts, "datetime", Clock):
            suite = m.Suite(root, None, True)
            for section in (suite.matrix, suite.parsing, suite.corruption, suite.history_and_dashboard,
                            suite.replay, suite.attempts, suite.races, suite.storage_profiles, suite.runtime_controls,
                            suite.ordered_lock_races, suite.final_edges, suite.missing_logs_parent):
                section()
            assert not suite.failures, suite.failures
            assert len(cases) == sum(suite.counts.values()) == 262
            assert len(suite.counts) == 25
            # Serial expectations for every possible linearization of the six
            # current races, not a frozen observation of a race winner.
            for case in cases:
                if case["category"] != "mixed-race":
                    continue
                commands = case["auxiliary"]["commands"]
                commands = [[a["text"] for a in argv] for argv in commands]
                case["auxiliary"]["variants"] = []
                count = len(commands)
                expected_count = 4 if case["label"].endswith("/adds") else 2
                assert count == expected_count, (case["id"], commands)
                initial = case["auxiliary"]["input"]
                for order in itertools.permutations(range(count)):
                    # Recreate the exact input using the source's own fixture
                    # at the identical root; preserve its captured ledger IDs.
                    w = last_workspace = Path(evidence.text(case["auxiliary"]["cwd"]).replace(TOKEN, str(root)))
                    if w.exists():
                        shutil.rmtree(w)
                    w.mkdir()
                    for entry in json.loads(evidence.trees[initial]):
                        path = w / entry["path"]
                        if entry["kind"] == "dir":
                            path.mkdir()
                        elif entry["kind"] == "link":
                            path.symlink_to(entry["target"].replace(TOKEN, str(root)))
                        else:
                            blob = evidence.blobs[entry["blob"]]
                            raw = b"".join(base64.b64decode(p) * n for p, n in blob["chunks"]).replace(TOKEN.encode(), str(root).encode())
                            path.write_bytes(raw)
                        if entry["kind"] != "link":
                            path.chmod(entry["mode"])
                    variant = dict(id=f"{case['id']}/linearization-" + "-".join(map(str, order)), category="linearization", operations=[])
                    current = variant
                    for index in order:
                        argv = [a.replace(TOKEN, str(root)) for a in commands[index]]
                        observed(argv, w, lambda argv=argv: original_python(argv, w), "linearization")
                    observed(["task", "list", str(w), "--json"], w,
                             lambda: original_python(["task", "list", str(w), "--json"], w), "linearization-list")
                    case["auxiliary"]["variants"].append(dict(order=order, operations=variant["operations"]))
                    current = None
            for backend in ("snapshot", "ledger"):
                current = dict(id="uncounted-closed-stdout/" + backend, category="closed-stdout", operations=[])
                guards.append(current)
                w = suite.fixture(backend)
                args = suite.args(w, backend, "add", ["Closed writer stdout"])
                start = len(rows)
                original_success(suite, w, backend, "add", args, check_list=False)
                rows[start]["closed_stdout"] = True
                if backend == "ledger":
                    candidate(suite, args, w)
                current = None
            result = dict(schema=1, pin=PIN, cases=cases, counts=dict(suite.counts), rows=rows, guards=guards,
                          trees=evidence.trees, blobs=evidence.blobs,
                          original_assertions=[dict(line=n.lineno, expression=ast.unparse(n.test))
                                               for n in ast.walk(ast.parse((archive / "tests/_task_writer_parity.py").read_bytes())) if isinstance(n, ast.Assert)])
            return result
    finally:
        stop(m.CHILDREN)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--historical-commit", required=True, choices=[PIN])
    parser.add_argument("--historical-root", type=Path)
    parser.add_argument("--capture-child", type=Path)
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args()
    assert sys.version_info[:3] == (3, 14, 8) and sys.flags.isolated and sys.dont_write_bytecode
    def interrupted(number, frame):
        raise KeyboardInterrupt(f"signal {number}")
    signal.signal(signal.SIGINT, interrupted)
    signal.signal(signal.SIGTERM, interrupted)
    project = Path(__file__).resolve().parents[1]
    helper = Path(__file__).with_name("freeze_integration_workspace_commands.py")
    common = load(helper, "verified_capture_helpers")
    destination = project / "tests/retirement/fixtures/integration_tasks_writers.json"
    proof_path = destination.with_name("integration_tasks_writers_provenance.json")
    if args.check:
        raw, proof = destination.read_bytes(), json.loads(proof_path.read_bytes())
        assert sha(raw) == proof["corpus_sha256"] and sha(Path(__file__).read_bytes()) == proof["tool_sha256"]
        assert sha(helper.read_bytes()) == proof["helper_sha256"]
        corpus = json.loads(raw)
        assert corpus["cases"] == proof["scenario_manifest"]
        assert len(corpus["cases"]) == sum(corpus["counts"].values()) == 262 and len(corpus["counts"]) == 25
        assert dict(Counter(case["category"] for case in corpus["cases"])) == corpus["counts"]
        row_ids = set()
        for row in corpus["rows"]:
            assert sha(row["json"].encode()) == row["sha256"] and json.loads(row["json"])["id"] == row["id"]
            assert row["id"] not in row_ids
            row_ids.add(row["id"])
        manifest_ids = []
        for case in corpus["cases"]:
            manifest_ids.extend(case["operations"])
            for variant in case.get("auxiliary", {}).get("variants", []):
                assert len(variant["operations"]) == len(variant["order"]) + 1
                manifest_ids.extend(variant["operations"])
        for guard in corpus["guards"]:
            manifest_ids.extend(guard["operations"])
        assert len(manifest_ids) == len(set(manifest_ids)) == len(row_ids) and set(manifest_ids) == row_ids
        decoded = {}
        for key, blob in corpus["blobs"].items():
            raw = b"".join(base64.b64decode(p, validate=True) * n for p, n in blob["chunks"])
            assert len(raw) == blob["length"] and sha(raw) == key
            decoded[key] = raw
        for key, raw in corpus["trees"].items():
            assert sha(raw.encode()) == key
            entries = json.loads(raw)
            assert len(entries) == len({entry["path"] for entry in entries})
            for entry in entries:
                assert not Path(entry["path"]).is_absolute() and ".." not in Path(entry["path"]).parts
                if "blob" in entry:
                    assert entry["blob"] in decoded
                if entry["path"].startswith("state/task-ledger/") and entry["path"].endswith(".frame") and entry.get("blob"):
                    frame = decoded[entry["blob"]]
                    if frame.startswith(b"{"):
                        value = json.loads(frame)
                        canonical = lambda value: json.dumps(value, ensure_ascii=False, sort_keys=True, separators=(",", ":"), allow_nan=False).encode()
                        payload = canonical(value["payload"])
                        assert type(value["length"]) is int and value["length"] == len(payload)
                        assert value["sha256"] == sha(payload) and frame == canonical(value) + b"\n"
        for envelope in corpus["rows"]:
            row = json.loads(envelope["json"])
            assert row["input"] in corpus["trees"] and row["output"] in corpus["trees"]
            assert row["stdout"] in decoded and row["stderr"] in decoded
            for view in (row["before_view"], row["after_view"]):
                if view:
                    assert view["revision"] == f"tasks-ledger:v1:{view['workspace_id']}:{view['epoch_id']}:{view['sequence']}:{sha(decoded[view['tasks']])}"
        assert len([case for case in corpus["cases"] if not case["operations"]]) == 13
        for case in corpus["cases"]:
            if case["category"] == "native-argument-profile":
                reference = case["auxiliary"]["reference"]
                assert reference["code"] == 1 and decoded[reference["stdout"]] == b"" and decoded[reference["stderr"]]
            if case["category"] == "native-source-profile":
                assert case["auxiliary"]["python_admitted_records"] == (65537 if case["label"] == "lines" else 1)
        print(f"verified 262 original cases, 25 categories, {len(corpus['rows'])} complete reference operations")
        return
    if args.capture_child:
        common.verify(project, args.historical_root)
        os.umask(0o022)
        result = capture(args.historical_root, args.capture_child, common)
        sys.stdout.buffer.write(encoded(result))
        return
    cache = Path(os.environ.get("XDG_CACHE_HOME", Path.home() / ".cache")) / "agent-test-runs"
    assert cache.is_dir() and not cache.resolve().is_relative_to("/tmp") and not cache.resolve().is_relative_to("/dev/shm")
    assert shutil.disk_usage(cache).free > 1024 ** 3
    with tempfile.TemporaryDirectory(prefix="integration-tasks-writers-", dir=cache) as temporary:
        run = Path(temporary)
        archive = args.historical_root
        if archive is None:
            archive = run / "archive"
            archive.mkdir()
            with tarfile.open(fileobj=io.BytesIO(subprocess.check_output(["git", "archive", PIN], cwd=project))) as stream:
                for member in stream:
                    if "__pycache__" not in Path(member.name).parts and not member.name.endswith(".pyc"):
                        stream.extract(member, archive, filter="data")
        pins = common.verify(project, archive)
        env = dict(PATH="/usr/bin:/bin", HOME=str(run / "capture"), TMPDIR=str(run), LANG="C.UTF-8", LC_ALL="C.UTF-8",
                   COVEN_MULTIPLEXER="", COVEN_COMMAND="coven", PYTHONINTMAXSTRDIGITS="4300")
        values = []
        work = run / "capture"
        for repeat in range(2):
            work.mkdir()
            with (run / "stdout").open("wb") as out, (run / "stderr").open("wb") as err:
                child = subprocess.Popen([sys.executable, "-I", "-B", str(Path(__file__).resolve()), "--historical-commit", PIN,
                                          "--historical-root", str(archive), "--capture-child", str(work)],
                                         cwd=archive, env=env, stdout=out, stderr=err, start_new_session=True)
                try:
                    assert child.wait(timeout=240) == 0, (run / "stderr").read_text()[-16000:]
                finally:
                    if child.poll() is None:
                        os.killpg(child.pid, signal.SIGTERM)
                        try:
                            child.wait(timeout=5)
                        except subprocess.TimeoutExpired:
                            os.killpg(child.pid, signal.SIGKILL)
                    child.wait()
            values.append(json.loads((run / "stdout").read_bytes()))
            shutil.rmtree(work)
        def difference(a, b, path="$"):
            if type(a) is not type(b):
                return path, type(a).__name__, type(b).__name__
            if isinstance(a, dict):
                if a.keys() != b.keys():
                    return path + ".keys", sorted(a.keys() - b.keys())[:2], sorted(b.keys() - a.keys())[:2]
                for key in a:
                    if a[key] != b[key]:
                        return difference(a[key], b[key], path + "." + key)
            if isinstance(a, list):
                if len(a) != len(b):
                    return path + ".length", len(a), len(b)
                for i, (left, right) in enumerate(zip(a, b)):
                    if left != right:
                        return difference(left, right, path + f"[{i}]")
            return path, str(a)[:400], str(b)[:400]
        assert values[0] == values[1], difference(values[0]["cases"], values[1]["cases"]) if values[0]["cases"] != values[1]["cases"] else difference(values[0]["rows"], values[1]["rows"])
        corpus = values[0]
        corpus["rows"] = [dict(id=row["id"], json=encoded(row).decode(), sha256=sha(encoded(row))) for row in corpus["rows"]]
        raw = encoded(corpus)
        proof = dict(pin=PIN, corpus_sha256=sha(raw), tool_sha256=sha(Path(__file__).read_bytes()), helper_sha256=sha(helper.read_bytes()),
                     source_sha256=pins, scenario_manifest=corpus["cases"],
                     reference_operation_manifest=[row["id"] for row in corpus["rows"]],
                     reference_operation_count=len(corpus["rows"]),
                     interpreter=dict(version=sys.version, sha256=sha(Path(sys.executable).read_bytes()), isolated=True, bytecode=False),
                     metadata_providers=["runner.coven.now", "uuid.uuid4", "runner.task_attempts.datetime.now", "runner.actions.ActionStore.location (root/device/inode only)"],
                     repeated_capture="complete corpus byte equivalence, including all serial linearization references; no race outcomes retained",
                     bindings="named fresh task/event/mutation UUIDv4 and UTC clock slots only; complete input guards; root/device/inode input metadata; original inode/file-mtime equality transitions with one-second native fixture initial mtimes",
                     dispositions={"python-peer": "historical-only qualification; all current add/assign peers are native CLI children",
                                   "ordered-queues": "independent OS flock, stopped admitted writer, real native prepare/import, resume and unchanged rejection",
                                   "warnings": "retain full Python callback ERROR leak and diagnostic text as reference; enforce original native warning counts/classes and no JSON stderr leak",
                                   "json": "opaque persisted bytes; independent structural JSON comparator retains arbitrary integers, float type/signed zero and strings",
                                   "hashes": "rehash captured expected projections/canonical tasks/frame payloads; never bind actual revisions, digests, receipt bytes or output hashes"})
        destination.write_bytes(raw)
        proof_path.write_bytes(encoded(proof))
        print(f"captured all 262 cases/25 categories, {len(corpus['rows'])} complete reference operations")
    print("owned capture groups stopped/reaped and exact run removed")


if __name__ == "__main__":
    main()
