#!/usr/bin/env python3
"""Optional complete workspace CLI reference capture from a verified Git export.

No candidate executable is an input. Run Python 3.14.8 -I -B with the explicit
historical pin. Generated fixtures are data; the normal Rust gates use no Python.
"""
import argparse
import ast
import base64
from collections import Counter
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
from unittest.mock import patch
import uuid

PIN = "a6ab8bfa27a069e21bb6126c1a40f453b5dae252"
TOKEN = "__INTEGRATION_WORKSPACE_RUN__"


def sha(raw):
    return hashlib.sha256(raw).hexdigest()


def encoded(value):
    return (json.dumps(value, ensure_ascii=True, sort_keys=True, indent=2,
                       allow_nan=False) + "\n").encode()


def verify(project, archive):
    assert archive.is_dir() and not archive.is_relative_to(project)
    assert not (archive / ".git").exists() and not list(archive.rglob("*.pyc"))
    listing = subprocess.check_output(["git", "ls-tree", "-rz", PIN], cwd=project)
    pins = {}
    for row in listing.split(b"\0"):
        if not row:
            continue
        descriptor, name = row.split(b"\t", 1)
        mode, kind, digest = descriptor.split()
        name = name.decode()
        if "__pycache__" in Path(name).parts or name.endswith(".pyc"):
            continue
        assert kind == b"blob", (name, kind)
        path = archive / name
        raw = os.readlink(path).encode() if mode == b"120000" else path.read_bytes()
        assert hashlib.sha1(b"blob " + str(len(raw)).encode() + b"\0" + raw).hexdigest() == digest.decode(), name
        pins[name] = sha(raw)
    assert sum(p.startswith("runner/") and p.endswith(".py") for p in pins) == 25
    assert "tests/_workspace_commands_parity.py" in pins
    assert "tests/_agent_directory_isolation.py" in pins
    assert {str(p.relative_to(archive)) for p in archive.rglob("*") if p.is_file() or p.is_symlink()} == set(pins)
    return pins


class Evidence:
    def __init__(self, root):
        self.root, self.blobs, self.trees = str(root).encode(), {}, {}

    def text(self, value):
        return str(value).replace(self.root.decode(), TOKEN)

    def blob(self, raw):
        # Bind only this owned capture root, on the expected/input side.
        raw = raw.replace(self.root, TOKEN.encode())
        digest = sha(raw)
        if digest not in self.blobs:
            chunks = []
            for start in range(0, len(raw), 4096):
                part = raw[start:start + 4096]
                if chunks and chunks[-1][0] == base64.b64encode(part).decode():
                    chunks[-1][1] += 1
                else:
                    chunks.append([base64.b64encode(part).decode(), 1])
            self.blobs[digest] = dict(length=len(raw), chunks=chunks)
        return digest

    def tree(self, root, exclude_git=False):
        entries = []
        for path in sorted(root.rglob("*")):
            if exclude_git and ".git" in path.relative_to(root).parts:
                continue
            s = path.lstat()
            entry = dict(path=path.relative_to(root).as_posix(), mode=stat.S_IMODE(s.st_mode),
                         links=s.st_nlink)
            if path.is_symlink():
                entry.update(kind="link", target=self.text(os.readlink(path)))
            elif path.is_dir():
                entry.update(kind="dir")
            elif path.is_file():
                entry.update(kind="file", blob=self.blob(path.read_bytes()))
            else:
                raise AssertionError(path)
            entries.append(entry)
        raw = encoded(entries)
        key = sha(raw)
        self.trees[key] = raw.decode()
        return key


def capture_commands(archive, root):
    sys.path[:0] = [str(archive), str(archive / "tests")]
    spec = importlib.util.spec_from_file_location("historical_workspace", archive / "tests/_workspace_commands_parity.py")
    m = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(m)
    evidence = Evidence(root)
    rows, scenarios, auxiliary = [], [], {}
    original_python, original_parity, original_run = m.python, m.Suite.parity, m.Suite.run
    current, in_parity = None, False
    serial = 0
    clock_serial = 0

    def identity():
        nonlocal serial
        serial += 1
        return uuid.UUID(int=(4 << 76) | (2 << 62) | serial)

    def clock():
        nonlocal clock_serial
        clock_serial += 1
        return f"2001-01-01T00:00:00.{clock_serial:06d}+00:00"

    def observed(suite, args, cwd, callback, profile=None):
        before = m.files(cwd)
        initial = evidence.tree(cwd)
        result = callback()
        after = m.files(cwd)
        transition = {}
        for name, value in after.items():
            old = before.get(name)
            transition[name] = dict(inode_same=old is not None and old[3] == value[3],
                                    mtime_same=old is not None and old[4] == value[4])
        rows.append(dict(id=f"{current['id']}/operation-{len(current['operations']) + 1}",
                         scenario=current["id"], argv=[evidence.text(a) for a in args],
                         cwd=evidence.text(cwd), input=initial, output=evidence.tree(cwd),
                         code=result[0], stdout=evidence.blob(result[1]), stderr=evidence.blob(result[2]),
                         transition=transition, profile=profile,
                         location={**m.actions.ActionStore(cwd).location(), "root": evidence.text(cwd)}))
        current["operations"].append(rows[-1]["id"])
        return result

    def candidate(suite, args, cwd):
        # Original semantic entrypoint and original Suite assertions. Process
        # behavior is exercised live by Rust; no current executable is captured.
        if str(args[0]) in ("init", "state"):
            return original_python(args, cwd)
        return observed(suite, args, cwd, lambda: original_python(args, cwd))

    def parity(suite, w, args, **kwargs):
        nonlocal in_parity
        start = len(rows)
        in_parity = True
        try:
            result = original_parity(suite, w, args, **kwargs)
        finally:
            in_parity = False
        assert len(rows) == start + 1
        rows[-1]["allowed"] = sorted(kwargs.get("allowed", ()))
        rows[-1]["warning"] = kwargs.get("warning", False)
        return result

    def python(args, cwd):
        frame = sys._getframe(1)
        if current and current["category"] == "native-profiles" and frame.f_code.co_name == "case":
            return observed(None, args, cwd, lambda: original_python(args, cwd),
                            profile=frame.f_locals["expected_code"] or "accept")
        return original_python(args, cwd)

    def run(suite, category, label, callback):
        nonlocal current
        current = dict(id=f"{category}/{label}", category=category, label=label, operations=[])
        scenarios.append(current)
        original_run(suite, category, label, callback)
        current = None

    m.Suite.candidate, m.Suite.parity, m.Suite.run, m.python = candidate, parity, run, python
    with patch.dict(os.environ, {"HOME": str(root / "home"), "COVEN_COMMAND": "coven", "COVEN_MULTIPLEXER": ""}), \
            patch.object(m.coven, "now", side_effect=clock), patch.object(uuid, "uuid4", side_effect=identity):
        suite = m.Suite(root, None, True)
        for section in (suite.matrix, suite.parsing, suite.history, suite.preflight,
                        suite.goal_reads, suite.preflight_order, suite.effects, suite.profiles, suite.loop):
            section()
        # The original mixed-writer input and independent render expectations;
        # the current driver runs live OS contenders, not these historical races.
        for holder in ("goal", "message", "status", "task"):
            w = suite.fixture()
            (w / "logs/messages.jsonl").write_bytes(b'{"ts":"old","from":"old","to":"old","body":"old"}\n')
            with m.storage.workspace_lock(w, w / "state/.workspace.lock"):
                pass
            initial = evidence.tree(w)
            original_python(["goal", w, "mixed goal"], w)
            if holder == "task":
                original_python(["task", "add", w, "mixed task", "--json"], w)
            auxiliary[holder] = dict(input=initial, cwd=evidence.text(w),
                                      dashboard=evidence.blob(m.coven.render_dashboard(w).encode()))
            scenarios.append(dict(id="mixed-flock-writers/" + holder, category="mixed-flock-writers", label=holder, operations=[]))
            suite.counts["mixed-flock-writers"] += 1
        for command in ("events", "messages"):
            scenarios.append(dict(id="native-stdout-io/" + command, category="native-stdout-io", label=command, operations=[]))
            suite.counts["native-stdout-io"] += 1
        assert not suite.failures, suite.failures
        assert all(s["operations"] or s["category"] in ("mixed-flock-writers", "native-stdout-io") for s in scenarios)
        auxiliary["base"] = evidence.tree(suite.base)
        result = dict(schema=1, pin=PIN, kind="commands", rows=rows, scenarios=scenarios,
                      counts=dict(suite.counts), blobs=evidence.blobs, trees=evidence.trees,
                      auxiliary=auxiliary, literal=m.ARG_LITERAL)
    return result


def capture_directory(archive, root):
    syntax = ast.parse((archive / "tests/_agent_directory_isolation.py").read_bytes())
    assertions = sum(isinstance(n, ast.Assert) for n in ast.walk(syntax))
    flow = sum(isinstance(n, (ast.Assert, ast.If, ast.For, ast.Try, ast.With)) for n in ast.walk(syntax))
    assert (assertions, flow) == (29, 67)
    sys.path[:0] = [str(archive), str(archive / "tests")]
    spec = importlib.util.spec_from_file_location("historical_directory", archive / "tests/_agent_directory_isolation.py")
    m = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(m)
    evidence = Evidence(root)
    rows, assets, stages = [], [], []
    original_run, original_temporary = subprocess.run, tempfile.TemporaryDirectory
    original_prepare, original_stage = m.coven.prepare_refresh, m.coven.stage_agent_launches
    control = root / "isolation-fixture/control 'quoted $path"
    counter = 0
    clock_counter = 0
    inherited_output = None

    def identity():
        nonlocal counter
        counter += 1
        return uuid.UUID(int=(4 << 76) | (2 << 62) | counter)

    def clock():
        nonlocal clock_counter
        clock_counter += 1
        return f"2002-01-01T00:00:00.{clock_counter:06d}+00:00"

    def temporary(*args, **kwargs):
        return original_temporary(prefix="isolation-fixture", dir=root)

    def prepare(workspace):
        value = original_prepare(workspace)
        # Both preflight and guarded preparations are retained, not just a
        # selected subset of asset output. No native asset bytes are captured.
        assets.append(dict(manifest=evidence.blob(value[0].encode()),
                           missing={k: evidence.blob(v.encode()) for k, v in value[1].items()},
                           starters={k: evidence.blob(v.encode()) for k, v in value[2].items()},
                           dashboard=evidence.blob(value[3].encode()), backend=value[4]))
        return value

    def stage(workspace, team):
        value = original_stage(workspace, team)
        stages.append(dict(backend=team["multiplexer"], agents={k: [evidence.text(v[0]), evidence.text(v[1])] for k, v in value.items()}))
        return value

    def run(argv, *args, **kwargs):
        nonlocal control, inherited_output
        if argv[0] != "HISTORICAL-COVEN-ONLY":
            if argv[0] in ("tmux", "herdr") and not kwargs.get("capture_output") and kwargs.get("stdout") is None:
                captured = original_run(argv, *args, **{**kwargs, "capture_output": True})
                if captured.stdout:
                    if inherited_output is not None:
                        inherited_output.append((len(sys.stdout.getvalue()), captured.stdout))
                    sys.stdout.write(captured.stdout)
                if captured.stderr:
                    sys.stderr.write(captured.stderr)
                return subprocess.CompletedProcess(argv, captured.returncode, None, None)
            return original_run(argv, *args, **kwargs)
        argv = list(map(str, argv[1:]))
        if argv[0] == "init":
            control = Path(argv[1])
        transcript = control.parent / "backend.jsonl"
        transcript_before = evidence.blob(transcript.read_bytes()) if transcript.exists() else None
        before_stats = {str(p.relative_to(control)): p.lstat() for p in control.rglob("*") if ".git" not in p.relative_to(control).parts}
        initial = evidence.tree(control, exclude_git=True)
        out, err = io.StringIO(), io.StringIO()
        inherited_output = []
        environment = kwargs.get("env") or dict(os.environ)
        with patch.dict(os.environ, environment, clear=True), contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            try:
                code = m.coven.main(argv)
            except SystemExit as exc:
                code = exc.code
        native_stdout = out.getvalue()
        for offset, text in reversed(inherited_output):
            assert native_stdout[offset:offset + len(text)] == text
            native_stdout = native_stdout[:offset] + native_stdout[offset + len(text):]
        after_stats = {str(p.relative_to(control)): p.lstat() for p in control.rglob("*") if ".git" not in p.relative_to(control).parts}
        rows.append(dict(id=f"directory-operation-{len(rows) + 1:03d}", argv=[evidence.text(a) for a in argv],
                         input=initial, output=evidence.tree(control, exclude_git=True),
                         code=code, stdout=evidence.blob(native_stdout.encode()), stderr=evidence.blob(err.getvalue().encode()),
                         reference_stdout=evidence.blob(out.getvalue().encode()),
                         inherited_backend_stdout=[dict(offset=offset, text=text) for offset, text in inherited_output],
                         env={k: evidence.text(v) for k, v in environment.items() if k.startswith("ISOLATION_") or k in ("PATH", "COVEN_MULTIPLEXER")},
                         transcript=evidence.blob(transcript.read_bytes()) if transcript.exists() else None,
                         transcript_before=transcript_before,
                         transition={name: dict(inode_same=name in before_stats and before_stats[name].st_ino == s.st_ino,
                                                mtime_same=name in before_stats and before_stats[name].st_mtime_ns == s.st_mtime_ns)
                                     for name, s in after_stats.items()},
                         location=m.coven.actions.ActionStore(control).location()))
        return subprocess.CompletedProcess(argv, code, out.getvalue(), err.getvalue())

    output = io.StringIO()
    with contextlib.chdir(root), patch.object(tempfile, "TemporaryDirectory", side_effect=temporary), \
            patch.object(subprocess, "run", side_effect=run), patch.object(m.coven, "prepare_refresh", side_effect=prepare), \
            patch.object(m.coven, "stage_agent_launches", side_effect=stage), \
            patch.object(m.coven, "now", side_effect=clock), \
            patch.object(uuid, "uuid4", side_effect=identity), contextlib.redirect_stdout(output):
        m.main("HISTORICAL-COVEN-ONLY")
    # TemporaryDirectory's random suffix is an explicitly bound owned root, not
    # arbitrary output normalization. All occurrences originate in fixture paths.
    suffix = control.parent.name
    def bind(value):
        if isinstance(value, str):
            return value.replace(suffix, "isolation-fixture")
        if isinstance(value, list):
            return [bind(v) for v in value]
        if isinstance(value, dict):
            return {k: bind(v) for k, v in value.items()}
        return value
    # Re-key every exact captured blob/tree after that expected-side root binding.
    new_blobs, key_map = {}, {}
    for key, item in evidence.blobs.items():
        raw = b"".join(base64.b64decode(part) * count for part, count in item["chunks"])
        raw = raw.replace(suffix.encode(), b"isolation-fixture")
        new_key = sha(raw)
        target = Evidence(root)
        target.blob(raw)
        new_blobs.update(target.blobs)
        key_map[key] = new_key
    new_trees = {}
    for key, raw in evidence.trees.items():
        entries = bind(json.loads(raw))
        for entry in entries:
            if "blob" in entry:
                entry["blob"] = key_map[entry["blob"]]
        new_raw = encoded(entries)
        key_map[key] = sha(new_raw)
        new_trees[sha(new_raw)] = new_raw.decode()
    def rekey(value):
        if isinstance(value, str):
            return key_map.get(value, bind(value))
        if isinstance(value, list):
            return [rekey(v) for v in value]
        if isinstance(value, dict):
            return {k: rekey(v) for k, v in value.items()}
        return value
    rows, assets, stages = rekey(rows), rekey(assets), rekey(stages)
    assert len(rows) == 76, len(rows)
    return dict(schema=1, pin=PIN, kind="directory", rows=rows, assets=assets, stages=stages,
                blobs=new_blobs, trees=new_trees, original_stdout=output.getvalue(),
                original_assertions=assertions, original_control_flow_signatures=flow,
                reference_guards={"invalid_mappings": 14, "valid_mapping_formats": 4,
                                  "stale_starter_preflight": 12, "stale_after_admission": 2,
                                  "transport_modes": 4, "unmounted_control_rounds": 4})


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--historical-commit", required=True, choices=[PIN])
    parser.add_argument("--historical-root", type=Path)
    parser.add_argument("--capture-child", type=Path)
    parser.add_argument("--check", action="store_true")
    parser.add_argument("--kind", choices=["commands", "directory"], default="commands")
    args = parser.parse_args()
    assert sys.version_info[:3] == (3, 14, 8) and sys.flags.isolated and sys.dont_write_bytecode
    project = Path(__file__).resolve().parents[1]
    destination = project / f"tests/retirement/fixtures/integration_workspace_{args.kind}.json"
    provenance_path = destination.with_name(f"integration_workspace_{args.kind}_provenance.json")
    if args.check:
        raw, provenance = destination.read_bytes(), json.loads(provenance_path.read_bytes())
        assert sha(raw) == provenance["corpus_sha256"]
        assert sha(Path(__file__).read_bytes()) == provenance["tool_sha256"]
        corpus = json.loads(raw)
        assert corpus.get("scenarios") == provenance["scenario_manifest"]
        rows = []
        for row in corpus["rows"]:
            assert sha(row["json"].encode()) == row["sha256"]
            assert json.loads(row["json"])["id"] == row["id"]
            rows.append(json.loads(row["json"]))
        decoded = {}
        for key, item in corpus["blobs"].items():
            value = b"".join(base64.b64decode(p, validate=True) * count for p, count in item["chunks"])
            assert len(value) == item["length"] and sha(value) == key
            decoded[key] = value
        for key, raw in corpus["trees"].items():
            assert sha(raw.encode()) == key
            entries = json.loads(raw)
            assert len({e["path"] for e in entries}) == len(entries)
            for entry in entries:
                assert not Path(entry["path"]).is_absolute() and ".." not in Path(entry["path"]).parts
                if "blob" in entry:
                    assert entry["blob"] in decoded
        for row in rows:
            assert row["input"] in corpus["trees"] and row["output"] in corpus["trees"]
            assert row["stdout"] in decoded and row["stderr"] in decoded
        assert corpus["source_sha256"] == provenance["source_sha256"]
        assert sum(p.startswith("runner/") and p.endswith(".py") for p in corpus["source_sha256"]) == 25
        if args.kind == "commands":
            assert len(rows) == 373 and len(corpus["scenarios"]) == 348
            assert [r["id"] for r in rows] == [op for s in corpus["scenarios"] for op in s["operations"]]
            assert dict(Counter(s["category"] for s in corpus["scenarios"])) == corpus["counts"]
            assert sum(bool(s["operations"]) for s in corpus["scenarios"]) == 342
        else:
            assert [r["id"] for r in rows] == [f"directory-operation-{i:03d}" for i in range(1, 77)]
            assert len(corpus["assets"]) == 14 and len(corpus["stages"]) == 24
            for index in range(4):
                output = {e["path"]: e for e in json.loads(corpus["trees"][rows[index + 1]["output"]])}
                for asset in corpus["assets"][index * 3:index * 3 + 3]:
                    assert output["tmux/coven.toml"]["blob"] == asset["manifest"]
                    assert output["dashboard.md"]["blob"] == asset["dashboard"]
                    assert all(output[path]["blob"] == blob for path, blob in asset["starters"].items())
        print(f"verified {len(corpus.get('scenarios', []))} scenarios, {len(corpus['rows'])} complete operations")
        return
    if args.capture_child:
        os.umask(0o022)
        pins = verify(project, args.historical_root)
        result = (capture_commands if args.kind == "commands" else capture_directory)(args.historical_root, args.capture_child)
        result["source_sha256"] = pins
        sys.stdout.buffer.write(encoded(result))
        return
    cache = Path(os.environ.get("XDG_CACHE_HOME", Path.home() / ".cache")) / "agent-test-runs"
    assert cache.is_dir() and not cache.resolve().is_relative_to("/tmp")
    assert not cache.resolve().is_relative_to("/dev/shm")
    assert shutil.disk_usage(cache).free > 1024 ** 3

    def interrupt(number, frame):
        raise KeyboardInterrupt(f"signal {number}")

    signal.signal(signal.SIGINT, interrupt)
    signal.signal(signal.SIGTERM, interrupt)
    with tempfile.TemporaryDirectory(prefix="integration-workspace-commands-", dir=cache) as temporary:
        run = Path(temporary)
        archive = args.historical_root
        if archive is None:
            archive = run / "archive"
            archive.mkdir()
            raw = subprocess.check_output(["git", "archive", PIN], cwd=project)
            with tarfile.open(fileobj=io.BytesIO(raw)) as stream:
                for member in stream:
                    if "__pycache__" not in Path(member.name).parts and not member.name.endswith(".pyc"):
                        stream.extract(member, archive, filter="data")
        pins = verify(project, archive)
        work = run / "capture"
        env = dict(PATH="/usr/bin:/bin", HOME=str(run), TMPDIR=str(run), LANG="C.UTF-8", LC_ALL="C.UTF-8",
                   COVEN_COMMAND="coven", COVEN_MULTIPLEXER="", PYTHONINTMAXSTRDIGITS="4300")
        captures = []
        for repeat in range(2):
            work.mkdir()
            stdout, stderr = run / "capture.stdout", run / "capture.stderr"
            with stdout.open("wb") as out, stderr.open("wb") as err:
                child = subprocess.Popen([sys.executable, "-I", "-B", str(Path(__file__).resolve()),
                                          "--historical-commit", PIN, "--historical-root", str(archive),
                                          "--kind", args.kind,
                                          "--capture-child", str(work)], cwd=archive, env=env,
                                         stdout=out, stderr=err, start_new_session=True)
                try:
                    assert child.wait(timeout=240) == 0, stderr.read_text()[-12000:]
                finally:
                    # Descendants may outlive a failed historical subprocess call.
                    try:
                        os.killpg(child.pid, signal.SIGKILL)
                    except ProcessLookupError:
                        pass
                    child.wait()
            result = json.loads(stdout.read_bytes())
            captures.append(result)
            shutil.rmtree(work)
        # Metadata in action-control fixtures is explicitly guarded/bound by the
        # native driver. Compare all other captured bytes, including opaque JSON.
        def stable(value):
            value = json.loads(encoded(value))
            blobs = {key: b"".join(base64.b64decode(p) * count for p, count in item["chunks"])
                     for key, item in value.pop("blobs").items()}
            trees = {}
            for key, tree in value.pop("trees").items():
                entries = json.loads(tree)
                for entry in entries:
                    if "blob" in entry:
                        raw = blobs[entry["blob"]]
                        if entry["path"] == "state/runtime-launch-control.json":
                            control = json.loads(raw)
                            if "location" in control:
                                control["location"]["device"] = control["location"]["inode"] = 0
                                raw = encoded(control)
                        entry["blob"] = sha(raw)
                trees[key] = entries
            for row in value["rows"]:
                row["input"] = trees[row["input"]]
                row["output"] = trees[row["output"]]
                row["location"]["device"] = row["location"]["inode"] = 0
            value["auxiliary"]["base"] = trees[value["auxiliary"]["base"]]
            for holder in ("goal", "message", "status", "task"):
                item = value["auxiliary"][holder]
                item["input"] = trees[item["input"]]
            return value
        if args.kind == "commands":
            assert stable(captures[0]) == stable(captures[1])
        else:
            # The CLI activation's location is the only OS identity in this
            # corpus; retain it verbatim and compare expanded content below.
            for value in captures:
                for row in value["rows"]:
                    row["location"]["root"] = row["argv"][1] if row["argv"][0] == "init" else TOKEN + "/isolation-fixture/control 'quoted $path"
            def stable_directory(value):
                value = json.loads(encoded(value))
                blobs = {key: b"".join(base64.b64decode(p) * count for p, count in blob["chunks"])
                         for key, blob in value.pop("blobs").items()}
                def location(raw):
                    try:
                        item = json.loads(raw)
                    except (ValueError, UnicodeDecodeError):
                        return raw
                    selected = item.get("control", item) if isinstance(item, dict) else None
                    if isinstance(selected, dict) and isinstance(selected.get("location"), dict):
                        for name in ("device", "inode"):
                            number = selected["location"][name]
                            for space in ("", " "):
                                raw = raw.replace(f'"{name}":{space}{number}'.encode(), f'"{name}":{space}0'.encode())
                    return raw
                trees = {}
                for key, raw in value.pop("trees").items():
                    entries = json.loads(raw)
                    for entry in entries:
                        if "blob" in entry:
                            raw = blobs[entry["blob"]]
                            if entry["path"] == "state/runtime-launch-control.json":
                                raw = location(raw)
                            entry["blob"] = sha(raw)
                    trees[key] = entries
                for row in value["rows"]:
                    row["input"], row["output"] = trees[row["input"]], trees[row["output"]]
                    for name in ("stdout", "stderr", "reference_stdout"):
                        row[name] = sha(location(blobs[row[name]]))
                    row["location"]["device"] = row["location"]["inode"] = 0
                return value
            assert stable_directory(captures[0]) == stable_directory(captures[1])
        captures[0]["rows"] = [dict(id=row["id"], json=encoded(row).decode(), sha256=sha(encoded(row)))
                                for row in captures[0]["rows"]]
        raw = encoded(captures[0])
        provenance = dict(pin=PIN, corpus_sha256=sha(raw), tool_sha256=sha(Path(__file__).read_bytes()),
                          source_sha256=pins, scenario_manifest=captures[0].get("scenarios"),
                          interpreter=dict(version=sys.version, sha256=sha(Path(sys.executable).read_bytes()), isolated=True, bytecode=False),
                          environment={**env, "HOME": "owned run", "TMPDIR": "owned disk-backed run"},
                          repeated_capture="complete expanded byte inventories, outputs, requests and transitions equal after named action-control OS location bindings",
                          bindings=["owned capture root", "new appended event UUIDv4 and UTC timestamps", "action-control location device/inode"],
                          metadata_providers=["runner.coven.now", "uuid.uuid4"],
                          filesystem_metadata="original full namespace/kind/mode/nlink and inode/mtime equality transitions; native fixtures use explicit one-second initial mtimes, retaining the original mode-time-inode recipe; only original relative identity/time predicates bind OS metadata",
                          original_assertions={name: [dict(line=n.lineno, expression=ast.unparse(n.test))
                                                     for n in ast.walk(ast.parse((archive / name).read_bytes())) if isinstance(n, ast.Assert)]
                                               for name in ("tests/_workspace_commands_parity.py", "tests/_agent_directory_isolation.py")},
                          historical_case_execution="commands: 342 original callbacks/373 operations, four independent mixed-writer setup expectations, two native-only pipe contracts; directory: complete original main including all original assertions",
                          dispositions={"mixed-flock-writers": "historical-only Python interoperability; current live independent OS holder and native CLI writers",
                                        "stdout-io": "current real pipe with read end closed before spawn",
                                        "isolation-backend-stdout": "historical inherited backend echoes retained in reference_stdout with exact offsets; native transport captures these internally, so stdout contains only historical CLI-owned bytes"})
        destination.write_bytes(raw)
        provenance_path.write_bytes(encoded(provenance))
        print(f"captured {len(captures[0].get('scenarios', []))} scenarios, {len(captures[0]['rows'])} complete operations")
    print("owned run removed after child process groups stopped and reaped")


if __name__ == "__main__":
    main()
