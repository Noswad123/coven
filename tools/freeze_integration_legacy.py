#!/usr/bin/env python3
"""Optional independent legacy lifecycle capture from an explicit pinned export.

No native Coven binary is accepted or executed. Only the archived std-only inert
transport is compiled. Run with Python 3.14.8 -I -B.
"""
import argparse
import base64
import contextlib
from datetime import datetime, timedelta, timezone
import hashlib
import importlib.util
import io
import json
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import tempfile
import uuid
from unittest.mock import patch

PIN = "a6ab8bfa27a069e21bb6126c1a40f453b5dae252"
HARNESS = "tests/_legacy_lifecycle_parity.py"


def sha(raw):
    return hashlib.sha256(raw).hexdigest()


def encoded(value):
    return (json.dumps(value, ensure_ascii=True, sort_keys=True, indent=2) + "\n").encode()


def blob(raw):
    return dict(base64=base64.b64encode(raw).decode(), sha256=sha(raw))


def sources(project, historical):
    paths = subprocess.check_output(["git", "ls-tree", "-r", "--name-only", PIN, "runner", "tests", "src", "Cargo.toml", "Cargo.lock", "build.rs"], cwd=project).decode().splitlines()
    paths = [p for p in paths if p.endswith((".py", ".rs")) or p.startswith("src/") or p in ("Cargo.toml", "Cargo.lock")]
    pins = {}
    for path in paths:
        raw = subprocess.check_output(["git", "show", f"{PIN}:{path}"], cwd=project)
        assert (historical / path).read_bytes() == raw, path
        pins[path] = sha(raw)
    assert sum(p.startswith("runner/") for p in pins) == 25
    assert HARNESS in pins and "tests/_runtime_launch_parity.py" in pins
    assert not list(historical.rglob("*.pyc")), "export must be bytecode free"
    return pins


def capture(historical, work, fixture, wrapper):
    sys.path[:0] = [str(historical / "tests"), str(historical)]
    spec = importlib.util.spec_from_file_location("legacy_capture_original", historical / HARNESS)
    original = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(original)
    steps, cases, profiles, failures = [], [], [], []
    identity = 0
    clock = 0

    def next_time():
        nonlocal clock
        clock += 1
        return (datetime(2000, 1, 1, tzinfo=timezone.utc) + timedelta(seconds=clock)).isoformat()

    def next_uuid():
        nonlocal identity
        identity += 1
        return uuid.UUID(int=(0x40008000000000000000 | identity), version=4)

    class Workspace(original.Workspace):
        def __init__(self, suite, name, backend):
            mkdir = Path.mkdir
            preserved = {suite.root / name, suite.root / (name + "-home"), suite.root / (name + "-caller")}
            def same_inode_mkdir(path, *args, **kwargs):
                if path in preserved and path.is_dir() and not kwargs.get("exist_ok", False):
                    assert not list(path.iterdir()), path
                    return None
                return mkdir(path, *args, **kwargs)
            with patch.object(Path, "mkdir", same_inode_mkdir):
                super().__init__(suite, name, backend)

        def start(self, *args, **kwargs):
            if not self.suite.current_case.startswith(("required-failure-", "agent-start-failure-")):
                return super().start(*args, **kwargs)
            workspace = self
            before, backend_before = original.files(self.root), self.backend_files()
            child = super().start(*args, **kwargs)
            class FailureCapture:
                def __getattr__(self, name):
                    return getattr(child, name)
                def communicate(self, *values, **options):
                    out, err = child.communicate(*values, **options)
                    failures.append(dict(case=workspace.suite.current_case, argv=list(args),
                                         code=child.returncode, stdout=blob(out), stderr=blob(err),
                                         before={k: blob(v) for k, v in sorted(before.items())},
                                         after={k: blob(v) for k, v in sorted(original.files(workspace.root).items())},
                                         backend_before={k: blob(v) for k, v in sorted(backend_before.items())},
                                         backend_after={k: blob(v) for k, v in sorted(workspace.backend_files().items())}))
                    return out, err
            return FailureCapture()

        def reject(self, route, *args):
            before, calls = original.files(self.root), self.records()
            child = self.start(*self.argv(route, *args))
            try:
                out, err = child.communicate(timeout=20)
            finally:
                if child.poll() is None:
                    child.kill()
                    child.communicate()
            assert child.returncode != 0
            profiles.append(dict(case=self.suite.current_case, route=route, args=list(args),
                                 stdout=blob(out), stderr=blob(err), code=child.returncode,
                                 before={k: blob(v) for k, v in sorted(before.items())},
                                 after={k: blob(v) for k, v in sorted(original.files(self.root).items())},
                                 calls_before=calls, calls_after=self.records()))
            # Python status historically probes a valid early agent before a
            # later invalid name. The native guard remains stricter, as the
            # original driver's non-parity rejection assertion requires.
            if route != "agent status" or args != ("clippy", "missing-late-agent"):
                assert self.records() == calls
            return out, err

        def run(self, *args, code=0, input=None, json_output=False):
            self.suite.calls += 1
            route = " ".join(args[:2]) if args[0] in ("action", "agent", "checkpoint") else args[0]
            self.suite.routes[route] += 1
            out, err = io.StringIO(), io.StringIO()
            with original.environment(self.env, self.caller), contextlib.redirect_stdout(out), contextlib.redirect_stderr(err), patch.object(sys, "stdin", io.StringIO((input or b"").decode())):
                status = original.coven.main(list(args))
            assert status == code, (args, status, out.getvalue(), err.getvalue())
            return json.loads(out.getvalue()) if json_output else (out.getvalue().encode(), err.getvalue().encode())

        def parity(self, route, *args, input=b"", code=0):
            before = original.files(self.root)
            backend_before = self.backend_files()
            out, err = self.run(*self.argv(route, *args), input=input, code=code)
            steps.append(dict(case=self.suite.current_case, workspace=self.root.name,
                              backend=self.backend, route=route, args=list(args), input=blob(input),
                              code=code, stdout=blob(out), stderr=blob(err),
                              before={k: blob(v) for k, v in sorted(before.items())},
                              after={k: blob(v) for k, v in sorted(original.files(self.root).items())},
                              backend_before={k: blob(v) for k, v in sorted(backend_before.items())},
                              backend_after={k: blob(v) for k, v in sorted(self.backend_files().items())}))
            self.suite.oracle_calls += 1
            return out

    class Suite(original.Suite):
        def workspace(self, name, backend="tmux"):
            workspace = Workspace(self, name, backend)
            self.workspaces.append(workspace)
            return workspace

        def case(self, name, function):
            self.current_case = name
            cases.append(name)
            super().case(name, function)

    @contextlib.contextmanager
    def fixed_directory(**_kwargs):
        yield str(work)

    @contextlib.contextmanager
    def owned_children():
        popen, children = subprocess.Popen, []
        def start(*args, **kwargs):
            kwargs["start_new_session"] = True
            child = popen(*args, **kwargs)
            children.append(child)
            return child
        try:
            with patch.object(subprocess, "Popen", side_effect=start):
                yield
        finally:
            for child in reversed(children):
                try:
                    os.killpg(child.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                child.wait()

    stdout = io.StringIO()
    with owned_children(), patch.object(original, "Suite", Suite), patch.object(original.tempfile, "TemporaryDirectory", fixed_directory), patch.object(original.coven, "now", side_effect=next_time), patch.object(original.coven.uuid, "uuid4", side_effect=next_uuid), patch.object(sys, "argv", [HARNESS, "--binary", str(wrapper), "--fixture", str(fixture)]), contextlib.redirect_stdout(stdout):
        original.main()
    summary = json.loads(stdout.getvalue().splitlines()[-1])
    assert summary["case_count"] == summary["attempted_cases"] == len(cases) == 53
    assert summary["failed_cases"] == 0
    return dict(schema_version=1, historical_commit=PIN, captured_root=str(work),
                captured_binary=str(wrapper), captured_fixture=str(fixture),
                cases=cases, steps=steps, failures=failures, historical_profiles=profiles, summary=summary, original_stdout=blob(stdout.getvalue().encode()))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--historical-root", required=True, type=Path)
    parser.add_argument("--check", action="store_true")
    parser.add_argument("--capture-child", nargs=3, metavar=("WORK", "FIXTURE", "WRAPPER"), help=argparse.SUPPRESS)
    args = parser.parse_args()
    assert sys.version_info[:3] == (3, 14, 8) and sys.flags.isolated and sys.dont_write_bytecode
    def interrupted(signum, _frame):
        raise KeyboardInterrupt(signum)
    signal.signal(signal.SIGTERM, interrupted)
    signal.signal(signal.SIGINT, interrupted)
    project = Path(__file__).resolve().parents[1]
    historical = args.historical_root.resolve(strict=True)
    assert historical != project and not historical.is_relative_to(project)
    pins = sources(project, historical)
    if args.capture_child:
        sys.stdout.buffer.write(encoded(capture(historical, *(Path(p) for p in args.capture_child))))
        return
    destination = project / "tests/retirement/fixtures"
    if args.check:
        raw = (destination / "integration_lifecycle_legacy.json").read_bytes()
        provenance = json.loads((destination / "integration_lifecycle_legacy_provenance.json").read_bytes())
        corpus = json.loads(raw)
        assert sha(raw) == provenance["corpus_sha256"]
        assert pins == provenance["source_sha256"]
        assert sha(Path(__file__).read_bytes()) == provenance["capture_tool_sha256"]
        assert corpus["cases"] == provenance["case_ids"] and len(corpus["cases"]) == 53
        assert [sha(encoded(step)) for step in corpus["steps"]] == provenance["step_sha256"]
        print("verified complete legacy corpus, ordered cases, inputs, outputs and source pins")
        return
    cache = Path.home() / ".cache/agent-test-runs"
    assert cache.is_dir() and shutil.disk_usage(cache).free > 512 * 1024 * 1024
    assert subprocess.check_output(["stat", "-f", "-c", "%T", str(cache)]).strip() not in (b"tmpfs", b"ramfs")

    with tempfile.TemporaryDirectory(prefix="integration-lifecycle-legacy-", dir=cache) as temporary:
        run = Path(temporary)
        fixture = run / "backend"
        env = dict(PATH="/usr/bin", HOME=str(run), LANG="C.UTF-8", LC_ALL="C.UTF-8", TMPDIR=str(run))
        rustc = subprocess.check_output(["rustup", "which", "rustc"]).decode().strip()
        compiler = subprocess.Popen([rustc, "--edition=2024", "-O", str(historical / "tests/support/legacy_backend_fixture.rs"), "-o", str(fixture)], env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE, start_new_session=True)
        try:
            _out, err = compiler.communicate(timeout=60)
            assert compiler.returncode == 0, err.decode()
        finally:
            try:
                os.killpg(compiler.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            compiler.wait()
        wrapper = run / "original-cli"
        wrapper.write_text(f"#!/usr/bin/env -S {sys.executable} -I -B\nimport sys, uuid, itertools\nsys.path.insert(0, {str(historical)!r})\nfrom runner import coven\ncoven.now = lambda: '2000-01-01T00:00:00+00:00'\nidentities = itertools.count(1048576)\ncoven.uuid.uuid4 = lambda: uuid.UUID(int=next(identities), version=4)\nraise SystemExit(coven.main(sys.argv[1:]))\n")
        wrapper.chmod(0o755)
        work = run / "work"
        work.mkdir()
        def run_capture():
            child = subprocess.Popen([sys.executable, "-I", "-B", str(Path(__file__).resolve()),
                                      "--historical-root", str(historical), "--capture-child",
                                      str(work), str(fixture), str(wrapper)], env=env, cwd=historical,
                                     stdout=subprocess.PIPE, stderr=subprocess.PIPE, start_new_session=True)
            try:
                out, err = child.communicate(timeout=120)
                assert child.returncode == 0, err.decode()
                return json.loads(out)
            finally:
                if child.poll() is None:
                    os.killpg(child.pid, signal.SIGTERM)
                    try:
                        child.wait(timeout=10)
                    except subprocess.TimeoutExpired:
                        os.killpg(child.pid, signal.SIGKILL)
                child.wait()
        first = run_capture()
        for child in work.iterdir():
            if child.name == "native only 'quoted bin":
                shutil.rmtree(child)
            elif child.is_dir():
                for entry in child.iterdir():
                    if entry.is_dir():
                        shutil.rmtree(entry)
                    else:
                        entry.unlink()
            else:
                child.unlink()
        second = run_capture()
        def difference(a, b, path="$"):
            if a == b:
                return None
            if isinstance(a, dict) and isinstance(b, dict) and a.keys() == b.keys():
                return next(filter(None, (difference(a[k], b[k], path + "." + k) for k in a)))
            if isinstance(a, list) and isinstance(b, list) and len(a) == len(b):
                return next(filter(None, (difference(x, y, path + f"[{i}]") for i, (x, y) in enumerate(zip(a, b)))))
            return path, str(a)[:300], str(b)[:300]
        assert first == second, ("repeat capture differs", difference(first, second))
        raw = encoded(first)
        provenance = dict(schema_version=1, historical_commit=PIN, source_sha256=pins,
                          corpus_sha256=sha(raw), capture_tool_sha256=sha(Path(__file__).read_bytes()),
                          case_ids=first["cases"], step_sha256=[sha(encoded(s)) for s in first["steps"]],
                          interpreter=sys.version, isolated=True, bytecode=False, repeat_equivalent=True,
                          capture="original Python main and original 53 scenario functions; no candidate Coven",
                          metadata_patches=["runner.coven.now", "runner.coven.uuid.uuid4"],
                          repeat_setup="reuse only empty exact workspace/home/caller setup directories at their original inodes",
                          dynamic_bindings=["coven.json.created_at", "history event_id/ts", "checkpoint decision_id/decided_at", "lead set_at including lead.cleared.previous", "runtime control workspace_id/epoch_id and OS location", "captured workspace root prefix"],
                          native_profile="original non-parity guards retain their native status/effect assertions; Python error wording is not imposed on native CLI")
        (destination / "integration_lifecycle_legacy.json").write_bytes(raw)
        (destination / "integration_lifecycle_legacy_provenance.json").write_bytes(encoded(provenance))
        print(f"captured {len(first['cases'])} cases and {len(first['steps'])} complete oracle transitions; repeat equivalent")


if __name__ == "__main__":
    main()
