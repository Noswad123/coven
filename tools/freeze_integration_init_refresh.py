#!/usr/bin/env python3
"""Freeze the original init/refresh CLI observations from an explicit Git export.

Python 3.14.8 -I -B only. Never reads expected data from a native executable.
The output includes complete trees and command streams, not a summary oracle.
"""
import argparse
import base64
from collections import Counter
import contextlib
from datetime import datetime, timezone, timedelta
import hashlib
import importlib
import json
import os
from pathlib import Path
import shutil
import signal
import stat
import subprocess
import sys
import tempfile
import uuid
from unittest import mock

PIN = "a6ab8bfa27a069e21bb6126c1a40f453b5dae252"
PROJECT = Path(__file__).resolve().parents[1]


def digest(raw):
    return hashlib.sha256(raw).hexdigest()


def encoded(value):
    return (json.dumps(value, ensure_ascii=True, sort_keys=True, indent=2,
                       allow_nan=False) + "\n").encode()


def verify(root):
    assert root != PROJECT and not root.is_relative_to(PROJECT)
    assert not (root / ".git").exists() and not list(root.rglob("*.pyc"))
    env = dict(PATH="/usr/bin:/bin", HOME="/dev/null", GIT_CONFIG_NOSYSTEM="1",
               GIT_CONFIG_GLOBAL="/dev/null", GIT_CONFIG_SYSTEM="/dev/null")
    def git(*args):
        return subprocess.check_output(["git", *args], cwd=PROJECT, env=env)
    names = git("ls-tree", "-r", "--name-only", PIN).decode().splitlines()
    names = [p for p in names if (p.startswith(("runner/", "src/", "examples/"))
                                  and not p.endswith(".pyc")) or p in (
        "tests/init.rs", "tests/state_refresh.rs", "tests/_init_parity.py",
        "tests/_state_refresh_parity.py")]
    assert sum(p.startswith("runner/") and p.endswith(".py") for p in names) == 25
    pins = {}
    for name in names:
        path = root / name
        assert not path.is_symlink() and path.is_file(), name
        raw = git("show", f"{PIN}:{name}")
        assert path.read_bytes() == raw, name
        pins[name] = digest(raw)
    return pins


class Capture:
    def __init__(self, root):
        self.root = root
        self.blobs, self.trees, self.rows, self.manifest = {}, {}, [], []
        self.scenario = "setup"
        self.semantic = None

    def text(self, value):
        return str(value).replace(str(self.root), "@ROOT@")

    def tree(self, root):
        entries = []
        inodes = {}
        if root.exists():
            for path in sorted(root.rglob("*")):
                m = path.lstat()
                row = dict(path=str(path.relative_to(root)), mode=stat.S_IMODE(m.st_mode))
                if stat.S_ISLNK(m.st_mode):
                    row.update(kind="link", target=self.text(os.readlink(path)))
                elif stat.S_ISDIR(m.st_mode):
                    row.update(kind="dir")
                elif stat.S_ISREG(m.st_mode):
                    raw = path.read_bytes().replace(str(self.root).encode(), b"@ROOT@")
                    key = digest(raw)
                    self.blobs[key] = dict(length=len(raw), base64=base64.b64encode(raw).decode())
                    row.update(kind="file", blob=key)
                    if m.st_nlink > 1:
                        row["hardlink"] = inodes.setdefault(m.st_ino, row["path"])
                elif stat.S_ISFIFO(m.st_mode):
                    row.update(kind="fifo")
                else:
                    raise AssertionError(path)
                entries.append(row)
        raw = encoded(entries)
        key = digest(raw)
        self.trees[key] = raw.decode()
        return key

    def observe(self, suite, args, cwd, execute, **kw):
        scope = Path(cwd)
        if self.scenario == "resolution/home":
            scope = self.root / "home"
        # Init's cwd can be the newly created current workspace; its parent is
        # needed to include missing destinations and symlink-resolution effects.
        if scope == self.root or not scope.is_relative_to(self.root):
            scope = self.root / f"case-{suite.serial}"
        elif scope.parent != self.root and scope.name == "workspace":
            scope = scope.parent
        before = self.tree(scope)
        before_stats = suite_files(scope)
        result = execute()
        after = self.tree(scope)
        after_stats = suite_files(scope)
        relations = {}
        for name in before_stats.keys() & after_stats.keys():
            a, b = before_stats[name], after_stats[name]
            relations[name] = dict(same_inode=a[0] == b[0], same_mtime=a[1] == b[1])
        environment = kw.get("env") or getattr(suite, "env", refresh.ENV)
        row = dict(id=f"{self.scenario}/{sum(r['scenario'] == self.scenario for r in self.rows)}",
                   scenario=self.scenario, scope=self.text(scope), cwd=self.text(cwd),
                   argv=[self.text(a) for a in args], input=before, output=after,
                   streams=[result[0], self.text(result[1]), self.text(result[2])],
                   stdout_sha256=digest(self.text(result[1]).encode()),
                   stderr_sha256=digest(self.text(result[2]).encode()),
                   relations=relations, semantic=self.semantic,
                   environment={k: self.text(v) for k, v in environment.items()
                                if k.startswith(("COVEN_", "XDG_")) or k == "HOME"},
                   umask=kw.get("mask", 0o022), limited=kw.get("limited", False))
        self.rows.append(row)
        return result


def suite_files(root):
    if not root.exists():
        return {}
    return {str(p.relative_to(root)): (p.lstat().st_ino, p.lstat().st_mtime_ns)
            for p in root.rglob("*")}


def capture(root, run, kind):
    global refresh
    sys.path[:0] = [str(root), str(root / "tests")]
    refresh = importlib.import_module("_state_refresh_parity")
    init = importlib.import_module("_init_parity")
    coven = refresh.coven
    moment = datetime(2026, 11, 28, 12, tzinfo=timezone.utc)
    clocks, identities = 0, 0
    def now():
        nonlocal clocks
        clocks += 1
        return (moment + timedelta(microseconds=clocks)).isoformat()
    def identity():
        nonlocal identities
        identities += 1
        return uuid.UUID(int=0xeeeeeeeeeeee4eee8000000000000000 + identities)
    class Clock(datetime):
        @classmethod
        def now(cls, tz=None):
            return moment
    home = run / "home"
    if kind != "init":
        home.mkdir()
    environment = dict(PATH="", HOME=str(home), LANG="C.UTF-8", LC_ALL="C.UTF-8",
                       TMPDIR=str(run), COVEN_COMMAND="/fixed path/'coven'",
                       COVEN_MULTIPLEXER="", PYTHONDONTWRITEBYTECODE="1",
                       PYTHONINTMAXSTRDIGITS="4300")
    cap = Capture(run)
    templates = {}
    cls = init.Suite if kind == "init" else refresh.Suite
    original_run, original_reject = cls.run, cls.reject
    def scenario(self, category, label, callback):
        cap.scenario = f"{category}/{label}"
        cap.manifest.append(dict(category=category, label=label))
        return original_run(self, category, label, callback)
    def reject(self, *args, **kwargs):
        previous = cap.semantic
        cap.semantic = kwargs.get("semantic")
        try:
            return original_reject(self, *args, **kwargs)
        finally:
            cap.semantic = previous
    cls.run, cls.reject = scenario, reject
    if kind == "init":
        original_call = cls.call
        def call(self, args, cwd, **kwargs):
            execute = lambda: original_call(self, args, cwd, **kwargs)
            if kwargs.get("oracle") and not (cap.scenario == "example-policy/local custom example" and kwargs.get("code")):
                return execute()
            return cap.observe(self, args, cwd, execute, **kwargs)
        cls.call = call
        # Providers only. The original complete Python init implementation and
        # refusal/normalization assertions still execute, including child guards.
        provider = (
            "from datetime import datetime,timezone,timedelta; import uuid\n"
            "_n=[0]; _u=[0]\n"
            "def _now():\n _n[0]+=1; return (datetime(2026,11,28,12,tzinfo=timezone.utc)+timedelta(microseconds=_n[0])).isoformat()\n"
            "def _uuid():\n _u[0]+=1; return uuid.UUID(int=0xeeeeeeeeeeee4eee8000000000000000+_u[0])\n"
            "coven.now=_now; uuid.uuid4=_uuid\n")
        init.ORACLE = [sys.executable, "-I", "-B", "-c",
                       init.ORACLE_CODE.replace("raise SystemExit", provider + "raise SystemExit")]
        original_spawn = cls.spawn
        invocation = 0
        def spawn(self, *args, **kwargs):
            nonlocal invocation
            invocation += 1
            unique = provider.replace("_n=[0]; _u=[0]", f"_n=[{invocation * 1000}]; _u=[{invocation * 1000}]")
            init.ORACLE = [sys.executable, "-I", "-B", "-c",
                           init.ORACLE_CODE.replace("raise SystemExit", unique + "raise SystemExit")]
            if kwargs.get("code") and "raise SystemExit(coven.main" in kwargs["code"]:
                kwargs["code"] = kwargs["code"].replace("raise SystemExit(coven.main", unique + "raise SystemExit(coven.main")
            popen = subprocess.Popen
            def isolated_child(argv, *items, **options):
                if Path(argv[0]).resolve() == Path(sys.executable).resolve() and "-I" not in argv[1:3]:
                    argv = [argv[0], "-I", *argv[1:]]
                return popen(argv, *items, **options)
            with mock.patch.object(subprocess, "Popen", side_effect=isolated_child):
                return original_spawn(self, *args, **kwargs)
        cls.spawn = spawn
        init.datetime = Clock
    else:
        original_candidate = cls.candidate
        def candidate(self, args, cwd, env=None):
            return cap.observe(self, args, cwd,
                               lambda: original_candidate(self, args, cwd, env), env=env)
        cls.candidate = candidate
    refresh.ENV = environment
    location = refresh.actions.ActionStore.location
    def fixed_location(self):
        value = location(self)
        return {**value, "device": 77112233, "inode": 88112233}
    runtime_guard = (contextlib.nullcontext() if kind == "init" else
                     mock.patch.object(coven.subprocess, "run", side_effect=AssertionError("runtime subprocess.run")))
    with mock.patch.dict(os.environ, environment, clear=True), \
            mock.patch.object(coven, "now", side_effect=now), \
            mock.patch.object(uuid, "uuid4", side_effect=identity), \
            mock.patch.object(refresh.actions.ActionStore, "location", fixed_location), runtime_guard:
        suite = cls(run, None, True)
        try:
            if kind == "init":
                suite.matrices()
            else:
                with mock.patch.object(coven, "send_to_agent_pane", side_effect=AssertionError("runtime")), \
                        mock.patch.object(coven, "agent_runtime_status", side_effect=AssertionError("runtime")):
                    suite.state_matrix()
                    suite.rejection_matrix()
                    suite.authority_edges()
                    suite.run("end-to-end", "native task/import/replay/diverge/repair/fresh/refresh", suite.history)
                    suite.refresh_matrix()
                    suite.runtime_control()
                    def canonical_default():
                        w = suite.fixture()
                        canonical = dict(environment, COVEN_COMMAND="coven")
                        with mock.patch.dict(os.environ, canonical, clear=True), \
                                mock.patch.object(refresh, "ENV", canonical):
                            suite.success(w, ["refresh", w], "refresh")
                    suite.run("native-profile", "canonical default command", canonical_default)
                    w = suite.fixture()
                    (w / "state/tasks.json").write_bytes(b'[\n  {\n    "id": "after-lock",\n    "title": "Task committed while refresh waited",\n    "status": "pending"\n  }\n]\n')
                    templates["queued-refresh-dashboard"] = dict(workspace=cap.text(w),
                        utf8=cap.text(coven.render_dashboard(w)))
            assert not suite.failures, suite.failures
        finally:
            if kind == "init":
                suite.cleanup()
            for child in tuple(refresh.CHILDREN):
                if child.poll() is None:
                    os.killpg(child.pid, signal.SIGKILL)
                child.communicate(timeout=3)
                refresh.CHILDREN.discard(child)
    return dict(schema_version=1, historical_commit=PIN, kind=kind,
                manifest=cap.manifest, counts=dict(suite.counts), rows=cap.rows,
                trees=cap.trees, blobs=cap.blobs,
                templates=templates,
                metadata_providers=["runner.coven.now", "uuid.uuid4",
                                    *( ["_init_parity.datetime.now", "child runner.coven.now", "child uuid.uuid4"] if kind == "init" else []),
                                    "runner.actions.ActionStore.location.device/inode"],
                original_failures=suite.failures)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--historical-root", type=Path, required=True)
    parser.add_argument("--output-root", type=Path, required=True)
    parser.add_argument("--kind", choices=("init", "refresh"), required=True)
    parser.add_argument("--worker", action="store_true")
    args = parser.parse_args()
    assert sys.version_info[:3] == (3, 14, 8) and sys.flags.isolated and sys.dont_write_bytecode
    root, output = args.historical_root.resolve(strict=True), args.output_root.resolve(strict=True)
    assert output.is_relative_to(Path.home() / ".cache/agent-test-runs")
    pins = verify(root)
    if args.worker:
        work = output / "work"
        work.mkdir()
        try:
            sys.stdout.buffer.write(encoded(capture(root, work, args.kind)))
        finally:
            shutil.rmtree(work)
        return
    repeats = []
    environment = dict(PATH="/usr/bin:/bin", HOME=str(Path.home()), LANG="C.UTF-8",
                       LC_ALL="C.UTF-8", TMPDIR=str(output))
    for _ in range(2):
        child = subprocess.Popen([sys.executable, "-I", "-B", str(Path(__file__).resolve()),
                                  "--historical-root", str(root), "--output-root", str(output),
                                  "--kind", args.kind, "--worker"], env=environment,
                                 stdout=subprocess.PIPE, start_new_session=True)
        try:
            raw, _ = child.communicate(timeout=600)
            assert child.returncode == 0
            repeats.append(raw)
        finally:
            if child.poll() is None:
                os.killpg(child.pid, signal.SIGTERM)
                try:
                    child.wait(timeout=15)
                except subprocess.TimeoutExpired:
                    os.killpg(child.pid, signal.SIGKILL)
            child.wait()
    if repeats[0] != repeats[1]:
        a, b = map(json.loads, repeats)
        for key in a:
            if a[key] != b[key]:
                if key == "rows":
                    for x, y in zip(a[key], b[key]):
                        if x != y:
                            print("first differing row", x["id"],
                                  {k: (x[k], y[k]) for k in x if x[k] != y[k]}, file=sys.stderr)
                            break
                else:
                    print("differing section", key, file=sys.stderr)
        raise AssertionError("independent repeat captures differ")
    assert verify(root) == pins
    data = json.loads(repeats[0])
    proof = dict(historical_commit=PIN, source_sha256=pins, runner_source_count=25,
                 corpus_sha256=digest(repeats[0]), capture_tool_sha256=digest(Path(__file__).read_bytes()),
                 interpreter=dict(version=sys.version, isolated=True, bytecode=False,
                                  sha256=digest(Path(sys.executable).read_bytes())),
                 repeat_capture_equal=True, row_ids=[r["id"] for r in data["rows"]],
                 counts=data["counts"], metadata_providers=data["metadata_providers"],
                 original_scenario_count=209 if args.kind == "init" else 191,
                 native_scenario_count=215 if args.kind == "init" else 208,
                 launch_profile="all historical Python children use -I -B; original process cleanup and child deadlines retained",
                 capture_deadline_seconds=600,
                 acceptance_deadline_disposition="The recording wrapper has its own 600-second budget; the native refresh parent retains the original 58-second wall-clock guard. This is a complete scenario/assertion capture, not a claim that the original Python main passed its 58-second timing guard on this filesystem.",
                 business_logic_patches=[])
    for suffix, raw in (("", repeats[0]), ("_provenance", encoded(proof))):
        path = output / f"integration_init_refresh_{args.kind}{suffix}.json"
        path.write_bytes(raw)
        print(path.name, len(raw), digest(raw))


if __name__ == "__main__":
    def interrupted(number, frame):
        raise KeyboardInterrupt(number)
    signal.signal(signal.SIGINT, interrupted)
    signal.signal(signal.SIGTERM, interrupted)
    main()
