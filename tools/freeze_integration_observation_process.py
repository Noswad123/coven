#!/usr/bin/env python3
"""Full historical process integration capture. Never consumes native goldens.

Python 3.14.8 -I -B; explicit external, bytecode-free pinned Git archive only.
Real Git and the original compiled inert producer are prerequisites. Original
Suite methods/checks run unchanged, in oracle-only mode. Race outcomes are saved
as historical evidence, never used as native race expectations.
"""
import argparse
import base64
import contextlib
import hashlib
import importlib.util
import inspect
import io
import json
import os
from pathlib import Path
import shutil
import signal
import stat
import subprocess
import sys
from types import SimpleNamespace
import uuid
from unittest.mock import patch

PIN = "a6ab8bfa27a069e21bb6126c1a40f453b5dae252"
HARNESS = "tests/_process_integrations_parity.py"
EXTRA = [HARNESS, "tests/process_integrations.rs", "tests/test_djinn_observation.py",
         "tests/support/process_integrations_producer.rs"]
STAMP = "2026-10-24T12:00:00+00:00"


def sha(raw):
    return hashlib.sha256(raw).hexdigest()


def encoded(value):
    return (json.dumps(value, ensure_ascii=True, sort_keys=True, allow_nan=False,
                       separators=(",", ":")) + "\n").encode()


def verify(project, root):
    assert root != project and not root.is_relative_to(project) and not project.is_relative_to(root)
    assert not (root / ".git").exists() and not list(root.rglob("*.pyc"))
    environment = dict(PATH="/usr/bin:/bin", HOME="/dev/null", LC_ALL="C", GIT_CONFIG_NOSYSTEM="1",
                       GIT_CONFIG_GLOBAL="/dev/null", GIT_CONFIG_SYSTEM="/dev/null", GIT_OPTIONAL_LOCKS="0")
    def git(*args):
        return subprocess.check_output(["git", *args], cwd=project, env=environment, timeout=10)
    paths = git("ls-tree", "-r", "--name-only", PIN, "runner", "examples").decode().splitlines()
    paths = sorted(p for p in paths if not p.endswith(".pyc")) + EXTRA
    assert len([p for p in paths if p.startswith("runner/")]) == 25
    assert sorted(str(p.relative_to(root)) for p in (root / "runner").rglob("*.py")) == sorted(p for p in paths if p.startswith("runner/"))
    pins = {}
    for name in paths:
        path = root / name
        assert all(not p.is_symlink() for p in [path, *path.parents]), name
        raw = git("show", f"{PIN}:{name}")
        assert path.is_file() and path.read_bytes() == raw, name
        pins[name] = sha(raw)
    return pins


class Store:
    def __init__(self):
        self.blobs, self.nodes, self.trees = {}, {}, {}

    def blob(self, raw):
        key = sha(raw)
        if key not in self.blobs:
            # Inclusive authority bounds are literal bytes plus repeated spaces.
            padding = len(raw) - len(raw.rstrip(b" "))
            prefix = raw[:-padding] if padding >= 1024 else raw
            self.blobs[key] = dict(base64=base64.b64encode(prefix).decode(),
                                   spaces=padding if padding >= 1024 else 0, length=len(raw))
        return key

    def tree(self, root):
        entries = {}
        def visit(path):
            info = path.lstat()
            relative = str(path.relative_to(root))
            if relative == "producer-fixture/calls.jsonl":
                return  # Full call rows are saved separately, including FD labels.
            node = dict(mode=stat.S_IMODE(info.st_mode), device=info.st_dev, inode=info.st_ino,
                        mtime_ns=info.st_mtime_ns, size=info.st_size)
            if stat.S_ISDIR(info.st_mode):
                node["kind"] = "directory"
            elif stat.S_ISLNK(info.st_mode):
                node.update(kind="symlink", target=os.readlink(path))
            elif stat.S_ISREG(info.st_mode):
                raw = path.read_bytes()
                if raw.startswith(b"\x7fELF") or raw[:4] in (b"\xcf\xfa\xed\xfe", b"\xfe\xed\xfa\xcf"):
                    node.update(kind="compiled-producer", sha256=sha(raw), source="tests/support/process_integrations_producer.rs")
                else:
                    node.update(kind="file", blob=self.blob(raw))
            else:
                raise AssertionError((path, info.st_mode))
            key = sha(encoded(node))
            self.nodes[key] = node
            entries[relative] = key
            if node["kind"] == "directory":
                for child in sorted(path.iterdir()):
                    visit(child)
        visit(root)
        key = sha(encoded(entries))
        self.trees[key] = entries
        return key


def capture(archive, run):
    project = Path(__file__).resolve().parents[1]
    pins = verify(project, archive)
    sys.path[:0] = [str(archive), str(archive / "tests")]
    spec = importlib.util.spec_from_file_location("historical_process", archive / HARNESS)
    original = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(original)
    from runner import repositories, coven
    from datetime import datetime
    class MetadataClock(datetime):
        @classmethod
        def now(cls, tz=None):
            return cls.fromisoformat(STAMP)
    root = run / "process-root"
    root.mkdir(mode=0o700)
    store, rows, git_calls = Store(), [], []
    registration_counter = iter(range(1, 1000))
    identities = SimpleNamespace(UUID=uuid.UUID, uuid4=lambda: uuid.UUID(f"00000000-0000-4000-8000-{next(registration_counter):012x}"))
    OriginalSuite = original.Suite

    class RecordingSuite(OriginalSuite):
        def git_run(self, cwd, *args):
            self.git_env.update(GIT_AUTHOR_DATE=STAMP, GIT_COMMITTER_DATE=STAMP)
            before = store.tree(root)
            raw = super().git_run(cwd, *args)
            git_calls.append(dict(id=f"git-{len(git_calls) + 1:03}", at_row=len(rows), cwd=str(cwd),
                argv=list(map(str, args)), stdout=store.blob(raw), before=before, after=store.tree(root)))
            return raw

        def invoke(self, args, cwd, env=None):
            frame = inspect.currentframe().f_back
            checked = frame.f_code.co_name == "check"
            local = frame.f_locals
            category = local["category"] if checked else "help" if "--help" in args else "native_init"
            scope = frame.f_back if checked else frame
            label = f"{scope.f_code.co_name}:{category}"
            if scope.f_code.co_name == "djinn" and 579 <= scope.f_lineno <= 588:
                label += ":" + scope.f_locals["name"]
            if scope.f_code.co_name == "readiness" and scope.f_lineno <= 508:
                label += ":" + scope.f_locals["variant"] + (":json" if "--json" in args else ":human")
            if scope.f_code.co_name == "repositories" and 305 <= scope.f_lineno <= 348:
                label += ":" + scope.f_locals["fmt"]
            if category == "malformed":
                label += ":" + scope.f_locals["raw"].hex()
            before = store.tree(root)
            result = super().invoke(args, cwd, env)
            calls = self.calls() if hasattr(self, "fixture") else []
            rows.append(dict(id=f"process-{len(rows) + 1:03}", category=category, scenario=f"{label}:{len(rows) + 1:03}",
                counted=category != "native_init", argv=list(map(str, args)), cwd=str(cwd),
                env=env or self.env, mutation=local.get("mutation", False) if checked else False,
                expected_calls=local.get("expected_calls") if checked else [],
                probe_cwd=str(local.get("probe_cwd") or cwd),
                before=before, after=store.tree(root),
                code=result[0], stdout=store.blob(result[1]), stderr=store.blob(result[2]), calls=calls,
                original_line=frame.f_lineno,
                known_lock=category == "known_lock_uncertainty"))
            return result

    output = io.StringIO()
    race_children = []
    popen = subprocess.Popen
    def track(*args, **kwargs):
        child = popen(*args, **kwargs)
        argv = list(map(str, args[0]))
        if len(argv) > 3 and argv[2] == str(archive / HARNESS) and argv[3] == "--oracle-child":
            race_children.append(child)
        return child
    try:
        with patch.object(repositories, "uuid", identities), patch.object(repositories, "datetime", MetadataClock), \
             patch.object(coven, "now", lambda: STAMP), patch.object(coven, "uuid", identities), \
             patch.object(subprocess, "Popen", track), \
             patch.object(sys, "argv", [str(archive / HARNESS)]), contextlib.redirect_stdout(output):
            suite = RecordingSuite(root, None, True)
            suite.repositories()
            race_before = store.tree(root)
            suite.races()  # Actual historical Python CLI children, never frozen native expectations.
            race_after = store.tree(root)
            suite.readiness()
            suite.djinn()
            suite.parser()
        races = []
        for child in race_children:
            out, err = child.communicate(timeout=1)
            races.append(dict(argv=list(map(str, child.args)), code=child.returncode,
                              stdout=store.blob(out), stderr=store.blob(err)))
        assert len(races) == 4
        return dict(schema_version=1, historical_commit=PIN, captured_root=str(root),
            rows=rows, git_calls=git_calls, trees=store.trees, nodes=store.nodes, blobs=store.blobs,
            historical_race_children=races, git_executable=str(suite.git),
            historical_counts=dict(sorted(suite.counts.items())), original_routes=list(original.ROUTES),
            owner_gates=list(original.OWNER_GATES), race_before=race_before, race_after=race_after,
            source_sha256=pins, compiler=dict(version=subprocess.check_output([str(suite.rustc), "--version"]).decode().strip(),
                command=[str(suite.rustc), "--edition=2021", "-o", str(suite.exe), str(archive / "tests/support/process_integrations_producer.rs")]),
            git_version=subprocess.check_output([str(suite.git), "--version"]).decode().strip())
    finally:
        shutil.rmtree(root)


def expand(corpus, identity):
    blob = corpus["blobs"][identity]
    raw = base64.b64decode(blob["base64"], validate=True) + b" " * blob["spaces"]
    assert len(raw) == blob["length"] and sha(raw) == identity
    return raw


def equivalent(first, second):
    """Original receipt exceptions and independently input-bound OS identities."""
    assert first["historical_counts"] == second["historical_counts"]
    assert len(first["rows"]) == len(second["rows"])
    revisions, filesystems = {}, {}
    for left, right in zip(first["rows"], second["rows"], strict=True):
        assert [left[k] for k in ("id", "category", "code", "cwd", "expected_calls")] == [right[k] for k in ("id", "category", "code", "cwd", "expected_calls")]
        assert [revisions.get(arg, arg) for arg in left["argv"]] == right["argv"]
        a, b = expand(first, left["stdout"]), expand(second, right["stdout"])
        if a.lstrip().startswith(b"{"):
            a, b = json.loads(a), json.loads(b)
            if "registration" in a:
                record = a["registration"]
                assert record.keys() == b["registration"].keys()
                identity = record["registration_id"]
                if identity not in filesystems:
                    tree = second["trees"][right["before"]]
                    paths = {"root": record["canonical_root"], "git_dir": record["git_dir"], "common_dir": record["common_dir"]}
                    filesystems[identity] = {key: {field: second["nodes"][tree[str(Path(path).relative_to(second["captured_root"]))]][field]
                                                 for field in ("device", "inode")} for key, path in paths.items()}
                record["filesystem"] = filesystems[identity]
                # Rebuild expected raw authority using the original input/output
                # format and the independently captured second-run OS identities.
                tree = second["trees"][right["after"]]
                name = str(Path(right["cwd"]).relative_to(second["captured_root"]) / "state/repository.json")
                raw = expand(second, second["nodes"][tree[name]]["blob"])
                left_tree = first["trees"][left["after"]]
                old_raw = expand(first, first["nodes"][left_tree[name]]["blob"])
                padding = len(old_raw) - len(old_raw.rstrip(b" "))
                if old_raw.rstrip(b" ").endswith(b"\n"):
                    expected_raw = (json.dumps(record, indent=2, ensure_ascii=False) + "\n").encode()
                else:
                    expected_raw = json.dumps(record, separators=(",", ":"), ensure_ascii=True).encode()
                if padding > 1024:
                    expected_raw += b" " * (len(old_raw) - len(expected_raw))
                assert raw == expected_raw and json.loads(raw) == record
                expected_revision = "repository-sha256:" + sha(b"coven.repository-registration:v1\0" + raw)
                assert b["revision"] == expected_revision
                revisions[a["revision"]] = expected_revision
                a["revision"] = expected_revision
            if "executable" in a:
                for field in ("identity", "identity_after"):
                    if a["executable"].get(field) is not None:
                        identity = a["executable"][field]
                        other = b["executable"][field]
                        assert identity["sha256"] == other["sha256"] and identity["size"] == other["size"]
                        for key in ("device", "inode", "mtime_ns"):
                            identity[key] = other[key]
            if left["argv"][0] == "worker":
                for probe in a.get("probes", []):
                    probe.pop("observed_at"); probe.pop("duration_ms")
                for probe in b.get("probes", []):
                    probe.pop("observed_at"); probe.pop("duration_ms")
            if left["argv"][0] == "observe":
                for key in ("started_at", "observed_at", "duration_ms"):
                    a.pop(key); b.pop(key)
            assert encoded(a) == encoded(b), left["id"]
        else:
            assert a == b, left["id"]
        assert expand(first, left["stderr"]) == expand(second, right["stderr"]), left["id"]
        assert len(left["calls"]) == len(right["calls"])
        for a, b in zip(left["calls"], right["calls"], strict=True):
            assert {k: v for k, v in a.items() if k != "fds"} == {k: v for k, v in b.items() if k != "fds"}
            assert len(a["fds"]) == len(b["fds"]) == 3


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--historical-root", required=True, type=Path)
    parser.add_argument("--output-root", required=True, type=Path)
    parser.add_argument("--worker", action="store_true", help=argparse.SUPPRESS)
    parser.add_argument("--write-fixtures", action="store_true")
    args = parser.parse_args()
    assert sys.version_info[:3] == (3, 14, 8) and sys.flags.isolated and sys.dont_write_bytecode
    project = Path(__file__).resolve().parents[1]
    archive, run = args.historical_root.resolve(strict=True), args.output_root.resolve(strict=True)
    cache = Path(os.environ.get("XDG_CACHE_HOME", Path.home() / ".cache")) / "agent-test-runs"
    assert run != cache.resolve() and run.is_relative_to(cache.resolve(strict=True))
    assert not run.is_relative_to(project) and Path(os.environ["TMPDIR"]).resolve(strict=True).is_relative_to(run)
    pins = verify(project, archive)
    if args.worker:
        sys.stdout.buffer.write(encoded(capture(archive, run)))
        return
    children = []
    def interrupted(number, frame):
        raise SystemExit(128 + number)
    signal.signal(signal.SIGINT, interrupted); signal.signal(signal.SIGTERM, interrupted)
    git, rustc = shutil.which("git"), shutil.which("rustc")
    assert git and rustc
    environment = dict(PATH=":".join(dict.fromkeys([str(Path(git).parent), str(Path(rustc).parent), "/usr/bin", "/bin"])),
        HOME=str(Path.home()), TMPDIR=os.environ["TMPDIR"], XDG_CACHE_HOME=str(cache.parent),
        LANG="C.UTF-8", LC_ALL="C.UTF-8", COVEN_MULTIPLEXER="", PYTHONDONTWRITEBYTECODE="1")
    results = []
    try:
        for _ in range(2):
            child = subprocess.Popen([sys.executable, "-I", "-B", str(Path(__file__).resolve()),
                "--historical-root", str(archive), "--output-root", str(run), "--worker"],
                env=environment, cwd=run, stdout=subprocess.PIPE, start_new_session=True)
            children.append(child)
            raw, _ = child.communicate(timeout=240)
            assert child.returncode == 0
            results.append(raw)
    finally:
        for child in children:
            if child.poll() is None:
                os.killpg(child.pid, signal.SIGTERM)
                try: child.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    os.killpg(child.pid, signal.SIGKILL); child.wait()
    corpus, repeat = map(json.loads, results)
    equivalent(corpus, repeat)
    assert verify(project, archive) == pins
    proof = dict(schema_version=1, historical_commit=PIN, corpus_sha256=sha(results[0]),
        source_sha256=pins, capture_tool_sha256=sha(Path(__file__).read_bytes()),
        interpreter=dict(version=sys.version, isolated=True, bytecode=False, sha256=sha(Path(sys.executable).read_bytes())),
        rows=len(corpus["rows"]), git_setup_calls=len(corpus["git_calls"]), historical_counts=corpus["historical_counts"],
        native_counts={**corpus["historical_counts"], "same_flock_cas_native": 2},
        row_ids=[row["id"] for row in corpus["rows"]], row_sha256={row["id"]: sha(encoded(row)) for row in corpus["rows"]},
        scenario_ids=[row["scenario"] for row in corpus["rows"]], producer_calls=sum(len(row["calls"]) for row in corpus["rows"]),
        repeat_equivalent=True, original_native_races=2, historical_python_races=2,
        race_disposition="Historical Python races remain capture-only. Native gate runs independent native CLI contenders in both launch orders under an independent libc flock; keeps original category counts, plus native death/reacquisition guards. No frozen race winner is replayed.",
        bindings="Expected roots at declared path slots; registration UUID/time original entropy exception; repository OS identities bound once from direct OS stats; revisions recomputed from bound expected raw protocol; producer SHA and metadata independently read from controlled compiled files; ONLY original probe/observer receipt timestamps/durations may bind native receipt values. FD names use original count/private-descriptor policy, never claim literal pipe identity parity.",
        git_input_policy="All historical Git input bytes retained. Native setup replays every real Git command with fixed fixture commit dates; kernel-dependent index stat/checksum/shared-index names remain generated by real Git, never overwritten with old index images. Complete actual Git byte/mode/inode/mtime trees are protected across every CLI call. Native-init generated source files likewise stay native-owned and are protected, not replaced by historical templates.",
        metadata_fixes=["runner.repositories.uuid.uuid4", "runner.repositories.datetime.now", "runner.coven.now (init metadata)", "runner.coven.uuid.uuid4 (init event metadata)",
                        "GIT_AUTHOR_DATE/GIT_COMMITTER_DATE (owned fixture commits only)", "sys.argv[0] original harness display identity"],
        compiler=corpus["compiler"], git_version=corpus["git_version"], environment={**environment, "TMPDIR":"<owned run>/tmp"})
    for name, raw in (("integration_observation_process.json", results[0]),
                      ("integration_observation_process_provenance.json", encoded(proof))):
        (run / name).write_bytes(raw)
        if args.write_fixtures: (project / "tests/retirement/fixtures" / name).write_bytes(raw)
        print(json.dumps(dict(file=name, bytes=len(raw), sha256=sha(raw))))
    print(json.dumps(dict(rows=len(corpus["rows"]), historical_counts=corpus["historical_counts"], git_calls=len(corpus["git_calls"]))))


if __name__ == "__main__":
    main()
