#!/usr/bin/env python3
"""Optional full group workflow capture from an explicit, pinned Git export.

Python 3.14.8 -I -B only. No current native CLI supplies expected output. The
original scenario functions and their assertions execute against the historical
CLI and the inert Rust socket peer. Only UUID/wall-clock metadata and the peer's
compiler selection are fixed; no business logic is replaced.
"""
import argparse
import base64
import contextlib
import datetime
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import re
import shutil
import signal
import stat
import subprocess
import sys
import time
from types import SimpleNamespace
import uuid
from unittest.mock import patch

PIN = "a6ab8bfa27a069e21bb6126c1a40f453b5dae252"
HARNESS = "tests/_group_observation_parity.py"
EPOCH = 1792861200000


def sha(raw):
    return hashlib.sha256(raw).hexdigest()


def encoded(value):
    return (json.dumps(value, sort_keys=True, ensure_ascii=True, allow_nan=False,
                       separators=(",", ":")) + "\n").encode()


def verify(project, root):
    assert root != project and not root.is_relative_to(project) and not project.is_relative_to(root)
    assert not (root / ".git").exists() and not list(root.rglob("*.pyc"))
    env = dict(PATH="/usr/bin:/bin", HOME="/dev/null", LC_ALL="C", GIT_CONFIG_NOSYSTEM="1",
               GIT_CONFIG_GLOBAL="/dev/null", GIT_CONFIG_SYSTEM="/dev/null", GIT_OPTIONAL_LOCKS="0")
    def git(*args):
        return subprocess.check_output(["git", *args], cwd=project, env=env, timeout=20)
    paths = git("ls-tree", "-r", "--name-only", PIN, "runner", "src").decode().splitlines()
    paths = [p for p in paths if p.endswith((".py", ".rs"))]
    runners = sorted(p for p in paths if p.startswith("runner/"))
    assert len(runners) == 25
    assert sorted(str(p.relative_to(root)) for p in (root / "runner").rglob("*.py")) == runners
    paths += [HARNESS, "tests/group_observation_workflow.rs", "tests/support/group_socket_fixture.rs",
              "tests/test_group_publisher.py", "tests/test_djinn_live_observation.py", "tests/test_djinn_observation.py"]
    pins = {}
    for name in sorted(paths):
        path = root / name
        assert all(not p.is_symlink() for p in [path, *path.parents]), name
        raw = git("show", f"{PIN}:{name}")
        assert path.is_file() and path.read_bytes() == raw, name
        pins[name] = sha(raw)
    return pins


class Blobs:
    def __init__(self):
        self.values = {}

    def add(self, raw):
        key = sha(raw)
        if key not in self.values:
            parts, start = [], 0
            for match in re.finditer(rb"(.)\1{127,}", raw, re.DOTALL):
                if match.start() > start:
                    parts.append(dict(literal=base64.b64encode(raw[start:match.start()]).decode()))
                parts.append(dict(byte=match[0][0], count=len(match[0])))
                start = match.end()
            if start < len(raw):
                parts.append(dict(literal=base64.b64encode(raw[start:]).decode()))
            self.values[key] = dict(length=len(raw), parts=parts)
        return key


def capture(root, run, pins):
    sys.path[:0] = [str(root), str(root / "tests")]
    spec = importlib.util.spec_from_file_location("historical_group_parent", root / HARNESS)
    h = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(h)
    for name, module in tuple(sys.modules.items()):
        if name == "runner" or name.startswith("runner.") or name.startswith("test_"):
            filename = getattr(module, "__file__", None)
            if filename:
                assert str(Path(filename).resolve().relative_to(root)) in pins, name
    blobs = Blobs()
    rows, cases = [], []
    processes = []
    active = ["init"]
    real_run = subprocess.run
    compiler = shutil.which("rustc")
    assert compiler

    def compiler_only(args, **kwargs):
        if list(args[:4]) == ["rustup", "run", "1.96.1", "rustc"]:
            args = [compiler, *args[4:]]
        return real_run(args, **kwargs)

    def inventory(base):
        result = {}
        for path in sorted(base.rglob("*")):
            rel = str(path.relative_to(base))
            if rel == "bin" or rel.startswith("bin/") or rel in {
                "w-h/peer/s", "w-h/peer/ready", "w-h/peer/calls.jsonl"}:
                continue
            info = path.lstat()
            item = dict(mode=stat.S_IMODE(info.st_mode))
            if stat.S_ISREG(info.st_mode):
                item.update(kind="file", blob=blobs.add(path.read_bytes()))
            elif stat.S_ISDIR(info.st_mode):
                item.update(kind="directory")
            elif stat.S_ISLNK(info.st_mode):
                item.update(kind="symlink", target=os.readlink(path))
            else:
                assert stat.S_ISFIFO(info.st_mode)
                item.update(kind="fifo")
            result[rel] = item
        return result

    def records():
        path = run / "w-h/peer/calls.jsonl"
        return [json.loads(line) for line in path.read_bytes().splitlines()] if path.exists() else []

    class HistoricalChild:
        """Real forked historical CLI at the old native-process boundary."""
        def __init__(self, args, cwd, env, stdout, stderr):
            assert args[1:3] == ["group", "publish"]
            self.args, self.start, self.scenario = args[1:], len(records()), active[0]
            self.returncode = None
            self.read, write = os.pipe()
            self.pid = os.fork()
            if self.pid == 0:
                os.close(self.read)
                signal.signal(signal.SIGINT, signal.default_int_handler)
                try:
                    result = h.python_cli(self.args, cwd, env)
                    payload = encoded(dict(code=result[0], stdout=base64.b64encode(result[1]).decode(), stderr=base64.b64encode(result[2]).decode()))
                    with os.fdopen(write, "wb") as output:
                        output.write(payload)
                    os._exit(0)
                except BaseException:
                    os._exit(1)
            os.close(write)

        def poll(self):
            if self.returncode is None:
                pid, code = os.waitpid(self.pid, os.WNOHANG)
                if pid:
                    self.returncode = os.waitstatus_to_exitcode(code)
            return self.returncode

        def send_signal(self, number):
            os.kill(self.pid, number)

        def kill(self):
            self.send_signal(signal.SIGKILL)

        def communicate(self, timeout=None):
            end = time.monotonic() + (timeout or 30)
            while self.poll() is None:
                assert time.monotonic() < end, "historical publisher child timeout"
                time.sleep(.005)
            with os.fdopen(self.read, "rb") as stream:
                data = stream.read()
            assert self.returncode == 0 and data, "historical publisher child failed"
            value = json.loads(data)
            self.returncode = value["code"]
            out, err = base64.b64decode(value["stdout"]), base64.b64decode(value["stderr"])
            processes.append(dict(scenario=self.scenario, argv=list(map(str, self.args)), code=self.returncode,
                                  stdout=blobs.add(out), stderr=blobs.add(err),
                                  requests=records()[self.start:]))
            return out, err

    @contextlib.contextmanager
    def case(suite, name):
        active[0] = name
        yield
        cases.append(name)

    def invoke(suite, args, cwd, env):
        before, start = inventory(run), len(records())
        unchanged_before = h.tree(cwd)
        result = h.python_cli(args, cwd, env)
        after = inventory(run)
        requests = records()[start:]
        revisions = {}
        for entry in (before.get("w/state/groups.json"), after.get("w/state/groups.json")):
            if entry:
                state = json.loads((run / "w/state/groups.json").read_bytes()) if entry == after.get("w/state/groups.json") else None
                # Retain independent protocol bytes for every reported revision.
                if state is None:
                    recipe = blobs.values[entry["blob"]]
                    raw = b"".join(base64.b64decode(p["literal"]) if "literal" in p else bytes([p["byte"]]) * p["count"] for p in recipe["parts"])
                    state = json.loads(raw)
                content = {key: state[key] for key in ("workspace_id", "content_revision", "groups")}
                protocol = json.dumps(content, sort_keys=True, ensure_ascii=False, allow_nan=False, separators=(",", ":")).encode()
                token = h.groups._revision(state)
                assert token.endswith(sha(b"coven.groups.content:v1\0" + protocol))
                revisions[token] = blobs.add(protocol)
        rows.append(dict(id=f"group-{len(rows):03}", scenario=active[0],
                         argv=[base64.b64encode(os.fsencode(str(a))).decode() for a in args],
                         cwd=str(cwd.relative_to(run)), before=before, after=after,
                         unchanged=h.tree(cwd) == unchanged_before,
                         code=result[0], stdout=blobs.add(result[1]), stderr=blobs.add(result[2]),
                         requests=requests, revision_protocols=revisions,
                         file_stats={str(p.relative_to(run)): dict(device=p.stat().st_dev, inode=p.stat().st_ino)
                                     for p in (run / "w-h/private").glob("*.json") if p.is_file()}))
        return result

    counter = iter(range(1, 10000))
    metadata_ids = iter(range(10000, 100000))
    ticks = iter(range(100000))
    original_datetime = datetime.datetime
    class Clock(original_datetime):
        @classmethod
        def now(cls, tz=None):
            return cls.fromtimestamp(EPOCH / 1000, datetime.timezone.utc) + datetime.timedelta(microseconds=next(ticks))
    with contextlib.ExitStack() as stack:
        stack.enter_context(patch.object(subprocess, "run", compiler_only))
        stack.enter_context(patch.object(h.Suite, "invoke", invoke))
        stack.enter_context(patch.object(h.Suite, "case", case))
        stack.enter_context(patch.object(h.groups, "uuid", SimpleNamespace(UUID=uuid.UUID, RFC_4122=uuid.RFC_4122,
            uuid4=lambda: uuid.UUID(f"00000000-0000-4000-8000-{next(counter):012x}"))))
        stack.enter_context(patch.object(datetime, "datetime", Clock))
        stack.enter_context(patch.object(h.groups, "datetime", Clock))
        stack.enter_context(patch.object(h.coven, "datetime", Clock))
        stack.enter_context(patch.object(uuid, "uuid4", lambda: uuid.UUID(f"00000000-0000-4000-8000-{next(metadata_ids):012x}")))
        stack.enter_context(patch.object(h.time, "time", lambda: EPOCH / 1000))
        suite = h.Suite(run, Path(sys.executable), True)
        workspace = suite.workspace("w")
        try:
            h.workflow(workspace)
            h.bignum_acceptance(workspace)
            h.reservation_endpoint_order(workspace)
            h.invalid_inputs(workspace)
            sequential_cases = list(cases)
            sequential_rows = len(rows)
            sequential_routes = dict(suite.routes)
            sequential_requests = len(records())
            sequential_final = inventory(run)
            suite.oracle_only = False
            with patch.object(subprocess, "Popen", HistoricalChild):
                h.concurrency(workspace)
            assert set(suite.routes) == h.REQUIRED and not suite.failures
            endpoint = Path(workspace.socket).stat()
            final = inventory(run)
        finally:
            workspace.close()
    return dict(schema_version=1, historical_commit=PIN, captured_root=str(run), epoch_ms=EPOCH,
                endpoint=dict(device=endpoint.st_dev, inode=endpoint.st_ino, uid=endpoint.st_uid),
                cases=cases, sequential_cases=sequential_cases, sequential_rows=sequential_rows,
                sequential_routes=sequential_routes, sequential_requests=sequential_requests,
                sequential_final=sequential_final, processes=processes, cas_reserve_race=suite.cas_reserve_race,
                rows=rows, blobs=blobs.values, final=final,
                route_calls=dict(suite.routes), socket_requests=len(records()), source_sha256=pins,
                owner_gates=list(h.OWNER_GATES))


def equivalence(value):
    # Compare full reconstructible captures modulo only original metadata slots.
    decoded = {}
    for key, recipe in value["blobs"].items():
        decoded[key] = b"".join(base64.b64decode(p["literal"]) if "literal" in p else bytes([p["byte"]]) * p["count"] for p in recipe["parts"])
    def clean(obj, field=""):
        if isinstance(obj, dict):
            return {k: clean(v, k) for k, v in obj.items() if k != "id" or not isinstance(v, str) or not v.startswith("coven-")}
        if isinstance(obj, list):
            return [clean(v, field) for v in obj]
        if field == "duration_ms":
            assert type(obj) in (int, float) and obj >= 0
            return "DURATION"
        if field == "expires_in_ms":
            assert type(obj) is int and 0 <= obj <= 3000
            return "REMAINING"
        if field == "valid_until_unix_ms" and type(obj) is int and obj > EPOCH:
            assert EPOCH - 50 < obj <= EPOCH + 2950
            return "BOUNDED_RECEIPT_DEADLINE"
        if field == "inode" and obj in (value["endpoint"]["inode"], value["endpoint"]["inode"] + 1):
            return "INODE+" + str(obj - value["endpoint"]["inode"])
        if isinstance(obj, str):
            return obj.replace(value["captured_root"], "ROOT")
        return obj
    def blob(key):
        raw = decoded[key]
        try:
            return clean(json.loads(raw))
        except (UnicodeError, ValueError):
            return base64.b64encode(raw.replace(value["captured_root"].encode(), b"ROOT")).decode()
    rows = []
    for row in value["rows"]:
        row = dict(row)
        file_inodes = {entry["inode"] for entry in row.pop("file_stats").values()}
        for slot in ("before", "after"):
            row[slot] = {p: {k: blob(v) if k == "blob" else clean(v) for k, v in e.items()} for p, e in row[slot].items()}
        row["stdout"], row["stderr"] = blob(row["stdout"]), blob(row["stderr"])
        def file_stats(obj):
            if isinstance(obj, dict):
                return {k: "FILE_INODE" if k == "inode" and v in file_inodes else file_stats(v) for k, v in obj.items()}
            if isinstance(obj, list):
                return [file_stats(v) for v in obj]
            return obj
        row["stdout"] = file_stats(row["stdout"])
        row["requests"] = [clean({k: v for k, v in r.items() if k != "id"}) for r in row["requests"]]
        # Revisions are independently verified above; their preimages compare here.
        row["revision_protocols"] = [blob(v) for v in row["revision_protocols"].values()]
        rows.append(row)
    # Revision strings necessarily include the dynamic inode's digest.
    def revisions(obj):
        if isinstance(obj, dict):
            return {k: revisions(v) for k, v in obj.items()}
        if isinstance(obj, list):
            return [revisions(v) for v in obj]
        if isinstance(obj, str) and obj.startswith("groups-v1:"):
            return obj.rsplit(":", 1)[0] + ":BOUND_PROTOCOL_DIGEST"
        return obj
    process_profiles = []
    for index, process in enumerate(value["processes"]):
        result = blob(process["stdout"])
        requests = [clean({k: v for k, v in request.items() if k != "id"}) for request in process["requests"]]
        if index in (0, 2):
            assert process["code"] == 130 and result["outcome"] == "interrupted"
            annotations = [request for request in requests if request["method"] == "pane.annotate"]
            assert len(annotations) in (1, 2)
            assert result["reserved_targets"] == result["reservation_attempted_targets"] == 2
            assert result["cycles"] == result["reservation_attempts"] == 1
            assert result["reservation_uncertain"] == result["rejected"] == 0
            assert result["acknowledged"] + result["uncertain"] == len(annotations)
            assert result["unsent"] == 2 - len(annotations)
            assert result["uncertain"] in (0, 1)
            for key in ("completed_cycles", "acknowledged", "unsent", "uncertain"):
                result[key] = "ORIGINAL_SIGINT_EOF_ALTERNATIVE"
            assert requests[0] == dict(method="session.snapshot", params={})
            for position, request in enumerate(annotations, 1):
                assert request["params"]["pane_id"] == f"w1:p{position}"
                assert request["params"]["expected_terminal_id"] == f"terminal-{position}"
            requests = requests[:2]
        process_profiles.append(dict(scenario=process["scenario"], code=process["code"],
                                     stdout=result, stderr=blob(process["stderr"]), requests=requests))
    return encoded(revisions(dict(rows=rows, processes=process_profiles)))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--historical-root", required=True, type=Path)
    parser.add_argument("--output-root", required=True, type=Path)
    parser.add_argument("--worker", action="store_true")
    args = parser.parse_args()
    assert sys.version_info[:3] == (3, 14, 8) and sys.flags.isolated and sys.dont_write_bytecode
    project = Path(__file__).resolve().parents[1]
    root, output = args.historical_root.resolve(strict=True), args.output_root.resolve(strict=True)
    cache = Path.home() / ".cache/agent-test-runs"
    assert output.is_relative_to(cache.resolve(strict=True))
    assert Path(os.environ["TMPDIR"]).resolve(strict=True).is_relative_to(output)
    pins = verify(project, root)
    if args.worker:
        run = output / "capture"
        run.mkdir(mode=0o700)
        try:
            sys.stdout.buffer.write(encoded(capture(root, run, pins)))
        finally:
            shutil.rmtree(run)
        return
    children = []
    def stop(*_):
        for child in children:
            if child.poll() is None:
                os.killpg(child.pid, signal.SIGTERM)
                try:
                    child.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    os.killpg(child.pid, signal.SIGKILL)
                    child.wait()
    def interrupted(number, _):
        raise SystemExit(128 + number)
    signal.signal(signal.SIGTERM, interrupted)
    signal.signal(signal.SIGINT, interrupted)
    captures = []
    env = dict(PATH=os.environ["PATH"], HOME=str(Path.home()), LANG="C.UTF-8", LC_ALL="C.UTF-8", TMPDIR=os.environ["TMPDIR"])
    try:
        for _ in range(2):
            child = subprocess.Popen([sys.executable, "-I", "-B", str(Path(__file__).resolve()),
                "--historical-root", str(root), "--output-root", str(output), "--worker"],
                cwd=output, env=env, stdout=subprocess.PIPE, start_new_session=True)
            children.append(child)
            raw, _ = child.communicate(timeout=180)
            assert child.returncode == 0, "historical group capture failed"
            captures.append(json.loads(raw))
    finally:
        stop()
    first, second = equivalence(captures[0]), equivalence(captures[1])
    if first != second:
        a, b = json.loads(first), json.loads(second)
        for x, y in zip(a["rows"], b["rows"], strict=True):
            if x != y:
                print("repeat difference", x["id"], [k for k in x if x[k] != y[k]], file=sys.stderr)
                for key in (k for k in x if x[k] != y[k]):
                    print(key, str(x[key])[:2000], str(y[key])[:2000], file=sys.stderr)
                break
        raise AssertionError("repeat group capture differs")
    assert verify(project, root) == pins
    corpus = encoded(captures[0])
    proof = dict(schema_version=1, historical_commit=PIN, corpus_sha256=sha(corpus), source_sha256=pins,
                 runner_source_count=25, source_count=len(pins), repeat_capture_equal=True,
                 capture_tool_sha256=sha(Path(__file__).read_bytes()), interpreter=sys.version,
                 interpreter_sha256=sha(Path(sys.executable).read_bytes()), scenario_ids=captures[0]["cases"],
                 interpreter_flags=dict(isolated=bool(sys.flags.isolated), bytecode=False),
                 cli_invocations=len(captures[0]["rows"]) + len(captures[0]["processes"]), socket_requests=captures[0]["socket_requests"],
                 metadata_fixes=["runner.groups.uuid.uuid4", "uuid.uuid4", "datetime.datetime.now", "runner.groups.datetime.now", "runner.coven.datetime.now", "time.time"],
                 compiler_disposition="historical inert peer only: installed rustc replaces rustup run 1.96.1 rustc",
                 repeat_equivalence="all CLI inputs, full reports/effects/protocols; only original clock/stat slots and enumerated SIGINT-vs-EOF scheduling alternatives",
                 native_only_process_boundary="original concurrency function executed against forked historical CLI children, never a native expected-output producer",
                 business_logic_patches=[], runtime_disposition="Python socket interoperability historical-only; native OS peer at acceptance",
                 dynamic_bindings=dict(
                     root="exact captured-root prefix, only disposable fixture paths",
                     identities="new workspace_id/group_id/participant_id slots only; canonical unique UUID v4 required",
                     authority_clocks="new binding.evidence.observed_at and live_attachment.attached_at slots only; bounded UTC timestamps",
                     os_stats="selected private Unix socket device/inode (+1 mismatch input), selected heartbeat device/inode; full path guards",
                     source_clock="sampled_at_ms only, preserving original -50/-4050/+5950 millisecond offsets",
                     receipt_clocks="non-binding started_at/observed_at/sample_received_at, duration_ms, expires_in_ms; original bounds",
                     annotation_deadline="integer source-expiry ceiling, emitted scalar and one-millisecond floor checked; never copied from a native digest/revision",
                     scheduling="only original SIGINT-versus-EOF ACK alternatives, independently checked against complete emitted requests"),
                 refusal_profiles="original parser/domain wording was not compared; retain full historical stderr, require original no-effect/no-connection boundaries and native diagnostics",
                 row_sha256=[sha(encoded(row)) for row in captures[0]["rows"]])
    (output / "integration_observation_group.json").write_bytes(corpus)
    (output / "integration_observation_group_provenance.json").write_bytes(encoded(proof))
    print(json.dumps(dict(corpus_sha256=sha(corpus), provenance_sha256=sha(encoded(proof)),
                          cases=len(captures[0]["cases"]), calls=len(captures[0]["rows"]))))


if __name__ == "__main__":
    main()
