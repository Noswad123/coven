#!/usr/bin/env python3
"""Optional full historical read-only evidence capture; never invokes native code.

Requires Python 3.14.8 -I -B and an explicit byte-verified external Git archive.
The original driver runs unchanged. Its native subprocess boundary is recorded
and evaluated with the historical Python CLI. Only the original native-only
refusal profiles are adapted for the driver's assertions, not the reference.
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
HARNESS = "tests/_rust_parity.py"
TOKEN = "__READONLY_ROOT__"
STAMP = "2026-10-24T12:00:00+00:00"


def sha(raw):
    return hashlib.sha256(raw).hexdigest()


def b64(raw):
    return base64.b64encode(raw).decode("ascii")


def encoded(value):
    return (json.dumps(value, sort_keys=True, ensure_ascii=True, allow_nan=False,
                       separators=(",", ":")) + "\n").encode()


def manifest():
    names = []
    for label in ("unicode-mixed", "combining", "precomposed", "bidi", "fox-bound", "ascii-bound", "controls"):
        names += [f"validate-{label}-utf8", f"validate-{label}-ascii"]
    fields = "schema_version contract task claimed_status summary confidence findings files_inspected files_changed checks blockers risks follow_ups references source_claim".split()
    names += ["validate-missing-" + field for field in fields]
    names += ["validate-" + label for label in (
        "schema-bool", "schema-float", "schema-string", "schema-two", "status-choice",
        "blank", "surrogate", "ascii-over", "fox-over", "escape", "confidence-type",
        "unknown-verified", "unknown-authorization", "path-parent", "path-empty-part",
        "path-dot-part", "path-backslash", "path-duplicate", "path-dot", "reference-control", "check-extra")]
    names += ["validate-" + label for label in (
        "invalid-utf8", "bom", "nonfinite", "overflow", "duplicate-root", "duplicate-escaped",
        "depth", "trailing", "valid-duplicate-summary", "valid-duplicate-id", "valid-duplicate-escaped-id",
        "input-bound", "input-over", "revision-missing", "revision-bigint", "revision-leading-zero")]
    for state in ("committed", "uncommitted", "unknown"):
        names += [f"validate-source-{state}-{missing}" for missing in ("complete", "repository_id", "source_sha", "state")]
    assert len(names) == 78
    rows = [(name, True) for name in names]
    rows += [(f"collection-create-inspect-{i}", True) for i in range(3)]
    rows += [("collection-list-" + name, True) for name in ("all", "task", "unmatched")]
    rows += [(f"corrupt-authorities-inspect-{i}", True) for i in range(3)]
    rows += [("corrupt-authorities-list", False)]
    for mode in ("truncated", "extra-newline", "pretty", "schema-bool", "identity", "bytes-bool", "owner"):
        rows += [(f"tamper-{mode}-inspect", True), (f"tamper-{mode}-unmatched-list", False)]
    rows += [("inert-orphan-list", True), ("non-utf8-workspace", False)]
    rows += [("parser-" + name, True) for name in ("execution-enable", "init-json", "session-execute", "task-remove")]
    rows += [(name, True) for name in (
        "leaf-alias", "fifo", "empty-path-validation", "workspace-alias", "entries-bound", "entries-over",
        "retained-bytes-bound", "retained-bytes-over", "archive-bytes-over", "identity-traversal")]
    assert len(rows) == 118 and sum(counted for _, counted in rows) == 109
    return rows


def verify(project, root):
    assert root != project and not root.is_relative_to(project) and not project.is_relative_to(root)
    assert not (root / ".git").exists() and not list(root.rglob("*.pyc"))
    env = dict(PATH="/usr/bin:/bin", HOME="/dev/null", LC_ALL="C", GIT_CONFIG_NOSYSTEM="1",
               GIT_CONFIG_GLOBAL="/dev/null", GIT_CONFIG_SYSTEM="/dev/null", GIT_OPTIONAL_LOCKS="0")
    def git(*args):
        return subprocess.check_output(["git", *args], cwd=project, env=env, timeout=10)
    runners = sorted(p for p in git("ls-tree", "-r", "--name-only", PIN, "runner").decode().splitlines()
                     if p.endswith(".py"))
    assert len(runners) == 25
    assert sorted(str(p.relative_to(root)) for p in (root / "runner").rglob("*.py")) == runners
    pins = {}
    for name in [*runners, HARNESS, "tests/native_parity.rs"]:
        path = root / name
        assert all(not parent.is_symlink() for parent in [path, *path.parents]), name
        raw = git("show", f"{PIN}:{name}")
        assert path.is_file() and path.read_bytes() == raw, name
        pins[name] = sha(raw)
    return pins


class Blobs:
    """Lossless byte recipes, not semantic approximations of large inputs."""
    def __init__(self):
        self.recipes, self.raw = {}, {}

    def add(self, raw):
        identity = sha(raw)
        if identity in self.recipes:
            return identity
        # Long common edges reuse already captured literal reference streams.
        best, score = None, 0
        for other, data in self.raw.items():
            if abs(len(data) - len(raw)) > 1024 * 1024:
                continue
            prefix = 0
            while prefix < min(len(raw), len(data)) and raw[prefix] == data[prefix]:
                prefix += 1
            suffix = 0
            while suffix < min(len(raw), len(data)) - prefix and raw[-1 - suffix] == data[-1 - suffix]:
                suffix += 1
            if prefix + suffix > score:
                best, score = (other, prefix, suffix, len(data)), prefix + suffix
        parts = []
        if best is not None and score > 256:
            other, prefix, suffix, size = best
            if prefix:
                parts.append(dict(blob=other, offset=0, length=prefix))
            middle = raw[prefix:len(raw) - suffix] if suffix else raw[prefix:]
        else:
            best, middle = None, raw
        # The original giant profiles are byte repetition plus literal edges.
        units = (b"\0", b" ", b"a", "\U0001f98a".encode(), b"\\ud83e\\udd8a")
        pending = bytearray()
        at = 0
        while at < len(middle):
            match = next((unit for unit in units if middle.startswith(unit * 64, at)), None)
            if match is None:
                pending.append(middle[at])
                at += 1
                continue
            if pending:
                parts.append(dict(literal=b64(pending)))
                pending.clear()
            end = at
            while middle.startswith(match, end):
                end += len(match)
            parts.append(dict(repeat=b64(match), count=(end - at) // len(match)))
            at = end
        if pending:
            parts.append(dict(literal=b64(pending)))
        if best is not None and best[2]:
            parts.append(dict(blob=best[0], offset=best[3] - best[2], length=best[2]))
        self.recipes[identity] = dict(length=len(raw), parts=parts)
        self.raw[identity] = raw
        return identity


def native_presentation(report):
    """Independent public record field order; no production encoder is called."""
    def ordered(value, fields):
        assert set(value) == set(fields.split()), (set(value), fields)
        return {key: value[key] for key in fields.split()}
    report = json.loads(json.dumps(report))
    report["verification"] = ordered(report["verification"],
        "worker_identity native_binding source checks task_completion")
    if "handoff" in report:
        handoff = report["handoff"]
        handoff["task"] = ordered(handoff["task"], "id owner revision")
        handoff["findings"] = [ordered(v, "priority claim evidence") for v in handoff["findings"]]
        handoff["checks"] = [ordered(v, "name claimed_outcome details evidence") for v in handoff["checks"]]
        handoff["references"] = [ordered(v, "kind uri") for v in handoff["references"]]
        if handoff["source_claim"] is not None:
            handoff["source_claim"] = ordered(handoff["source_claim"], "state repository_id base_sha source_sha tree_sha")
        report["handoff"] = ordered(handoff,
            "schema_version contract task claimed_status summary confidence findings files_inspected files_changed checks blockers risks follow_ups references source_claim")
        fields = "schema_version contract assessment authorization dispatchable verification handoff "
        if "collection_id" in report:
            report["task_binding"] = ordered(report["task_binding"], "task_id owner revision task_sha256")
            fields += "collection_id handoff_sha256 handoff_bytes task_binding workspace_at_collection artifact_path current_task_binding"
        else:
            fields += "handoff_sha256 handoff_bytes"
    else:
        for item in report["collections"]:
            item["task"] = ordered(item["task"], "id owner revision")
        report["collections"] = [ordered(v, "collection_id task claimed_status summary artifact_path") for v in report["collections"]]
        fields = "schema_version contract assessment authorization dispatchable verification collections selected_collection_count observed_collection_count current_task_binding"
    return (json.dumps(ordered(report, fields), ensure_ascii=True, allow_nan=False,
                       separators=(",", ":")) + "\n").encode()


def capture(archive, run):
    project = Path(__file__).resolve().parents[1]
    pins = verify(project, archive)
    sys.path[:0] = [str(archive), str(archive / "tests")]
    spec = importlib.util.spec_from_file_location("original_readonly", archive / HARNESS)
    original = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(original)
    from runner import coven, task_ledger
    root = run / "scenario-root"
    blobs = Blobs()
    profiles, rows = {}, []
    scenarios = manifest()

    @contextlib.contextmanager
    def scenario_directory(*args, **kwargs):
        assert not args and kwargs == dict(prefix="coven-rust-")
        root.mkdir(mode=0o700)
        try:
            yield str(root)
        finally:
            shutil.rmtree(root)

    def inventory():
        result = []
        def visit(path):
            info = path.lstat()
            item = dict(path=b64(os.fsencode(path.relative_to(root))), mode=stat.S_IMODE(info.st_mode))
            if stat.S_ISDIR(info.st_mode):
                item["kind"] = "directory"
            elif stat.S_ISLNK(info.st_mode):
                target = os.fsencode(os.readlink(path))
                prefix = os.fsencode(root) + b"/"
                item.update(kind="symlink", target=b64(target[len(prefix):] if target.startswith(prefix) else target),
                            target_root=target.startswith(prefix))
            elif stat.S_ISFIFO(info.st_mode):
                item["kind"] = "fifo"
            else:
                assert stat.S_ISREG(info.st_mode)
                item.update(kind="file", blob=blobs.add(path.read_bytes()))
            result.append(item)
            if item["kind"] == "directory":
                for child in sorted(path.iterdir(), key=os.fsencode):
                    visit(child)
        visit(root)
        raw = encoded(result)
        identity = sha(raw)
        profiles[identity] = result
        return identity

    def os_snapshot():
        result = {}
        def visit(path):
            info = path.lstat()
            content = (sha(path.read_bytes()) if stat.S_ISREG(info.st_mode) else
                       os.readlink(path) if stat.S_ISLNK(info.st_mode) else None)
            result[os.fsencode(path.relative_to(root))] = (info.st_mode, info.st_dev, info.st_ino,
                info.st_nlink, info.st_uid, info.st_gid, info.st_mtime_ns, content)
            if stat.S_ISDIR(info.st_mode):
                for child in path.iterdir():
                    visit(child)
        visit(root)
        return result

    def invoke(command, **kwargs):
        assert command[0] == "CAPTURE-HISTORICAL-REFERENCE-ONLY"
        index = len(rows)
        label, counted = scenarios[index]
        args = list(map(os.fspath, command[1:]))
        frame = inspect.currentframe().f_back
        while frame.f_code.co_filename != str(archive / HARNESS) or frame.f_code.co_name not in {"main", "validate_case"}:
            frame = frame.f_back
        line = frame.f_lineno
        before = inventory()
        before_os = os_snapshot()
        stdout, stderr = io.StringIO(), io.StringIO()
        env = kwargs.get("env", dict(os.environ))
        with contextlib.chdir(root), patch.dict(os.environ, env, clear=True), contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
            try:
                code = coven.main(args)
            except SystemExit as exc:
                code = exc.code
        reference_out, reference_err = stdout.getvalue().encode("ascii"), stderr.getvalue().encode("ascii")
        assert inventory() == before, (label, "historical readonly operation changed inputs")
        assert os_snapshot() == before_os, (label, "historical operation changed actual OS metadata/bytes")
        report = json.loads(reference_out) if code == 0 else None
        bindings = []
        if report is not None:
            targets = report.get("collections", []) if "collections" in report else [report]
            for at, target in enumerate(targets):
                if "artifact_path" in target:
                    prefix = str(root) + "/"
                    assert target["artifact_path"].startswith(prefix)
                    target["artifact_path"] = TOKEN + target["artifact_path"][len(str(root)):]
                    bindings.append(f"/collections/{at}/artifact_path" if "collections" in report else "/artifact_path")
        native_code = 1 if label == "non-utf8-workspace" else 2 if label.startswith("parser-") else code
        profile = ("non-unicode-native-refusal" if label == "non-utf8-workspace" else
                   "original-parser-refusal" if label.startswith("parser-") else
                   "complete-report-bytes" if code == 0 else "original-domain-refusal")
        expected_out = native_presentation(report) if native_code == 0 else b""
        expected_err = b"[ERROR] non_unicode_path_unsupported\n" if label == "non-utf8-workspace" else b""
        argv = []
        prefix = os.fsencode(root) + b"/"
        for arg in args:
            raw = os.fsencode(arg)
            argv.append(dict(path=b64(raw[len(prefix):])) if raw.startswith(prefix) else dict(literal=b64(raw)))
        row = dict(id=f"readonly-{index + 1:03}", scenario=label, counted=counted, original_line=line,
                   argv=argv, profile=profile, inventory=before, after_inventory=before,
                   reference=dict(code=code, stdout=blobs.add(reference_out), stderr=blobs.add(reference_err)),
                   reference_no_effects=True,
                   native=dict(code=native_code, stdout=blobs.add(expected_out), stderr=blobs.add(expected_err)),
                   expected_root_bindings=bindings if native_code == 0 else [],
                   non_utf8_task_id=report["handoff"]["task"]["id"] if label == "non-utf8-workspace" else None,
                   empty_path=label == "empty-path-validation")
        rows.append(row)
        # Feed the unchanged driver's original assertions, not its expected corpus.
        # Historical bytes above are retained even for the explicit path profile.
        return subprocess.CompletedProcess(command, native_code,
            reference_out if native_code == 0 else b"", expected_err or reference_err)

    def audit(event, args):
        if event in {"subprocess.Popen", "os.system", "socket.__new__", "sqlite3.connect", "urllib.Request"}:
            raise AssertionError(("external effect forbidden during historical capture", event))

    sys.addaudithook(audit)
    counter = iter(range(1, 1000))
    identities = SimpleNamespace(UUID=uuid.UUID, uuid4=lambda: uuid.UUID(f"00000000-0000-4000-8000-{next(counter):012x}"))
    output = io.StringIO()
    with patch.object(original.tempfile, "TemporaryDirectory", scenario_directory), \
         patch.object(original.subprocess, "run", invoke), \
         patch.object(sys, "argv", [str(archive / HARNESS)]), \
         patch.object(coven, "now", lambda: STAMP), \
         patch.object(coven, "uuid", identities), patch.object(task_ledger, "uuid", identities), \
         contextlib.redirect_stdout(output):
        original.main("CAPTURE-HISTORICAL-REFERENCE-ONLY")
    summary_raw = output.getvalue().encode("ascii")
    summary = json.loads(summary_raw)
    assert summary == dict(native_python_parity_cases=109, known_deferred_path_reporting_limit=1,
                           native_mutations_enabled=False), summary
    assert len(rows) == 118 and sum(row["counted"] for row in rows) == 109
    return dict(schema_version=1, historical_commit=PIN, captured_root=str(root),
                cases=rows, inventories=profiles, blobs=blobs.recipes,
                original_summary=summary, original_stdout=blobs.add(summary_raw),
                source_sha256=pins)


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
    assert not run.is_relative_to(project) and not run.is_relative_to(archive)
    assert Path(os.environ["TMPDIR"]).resolve(strict=True).is_relative_to(run)
    pins = verify(project, archive)
    if args.worker:
        sys.stdout.buffer.write(encoded(capture(archive, run)))
        return
    children = []
    def interrupt(number, frame):
        raise SystemExit(128 + number)
    signal.signal(signal.SIGINT, interrupt)
    signal.signal(signal.SIGTERM, interrupt)
    env = dict(PATH="/usr/bin:/bin", HOME=str(Path.home()), LANG="C.UTF-8", LC_ALL="C.UTF-8",
               TMPDIR=os.environ["TMPDIR"], XDG_CACHE_HOME=str(cache.parent), COVEN_MULTIPLEXER="")
    results = []
    try:
        for _ in range(2):
            child = subprocess.Popen([sys.executable, "-I", "-B", str(Path(__file__).resolve()),
                "--historical-root", str(archive), "--output-root", str(run), "--worker"],
                cwd=run, env=env, stdout=subprocess.PIPE, start_new_session=True)
            children.append(child)
            raw, _ = child.communicate(timeout=180)
            assert child.returncode == 0, "historical capture failed"
            results.append(raw)
    finally:
        for child in children:
            if child.poll() is None:
                os.killpg(child.pid, signal.SIGTERM)
                try:
                    child.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    os.killpg(child.pid, signal.SIGKILL)
                    child.wait()
    assert results[0] == results[1], "historical repeats differ"
    assert verify(project, archive) == pins
    raw, corpus = results[0], json.loads(results[0])
    proof = dict(schema_version=1, historical_commit=PIN, corpus_sha256=sha(raw),
        source_sha256=pins, capture_tool_sha256=sha(Path(__file__).read_bytes()),
        interpreter=dict(version=sys.version, sha256=sha(Path(sys.executable).read_bytes()), isolated=True, bytecode=False),
        repeat_capture_equal=True, counted_cases=109, cli_invocations=118,
        scenario_ids=[row["scenario"] for row in corpus["cases"]],
        uncounted_guards=[row["scenario"] for row in corpus["cases"] if not row["counted"]],
        row_sha256={row["id"]: sha(encoded(row)) for row in corpus["cases"]},
        inventory_sha256={key: sha(encoded(value)) for key, value in corpus["inventories"].items()},
        metadata_fixes=["runner.coven.now (workspace/task/event metadata only)",
                        "runner.coven.uuid.uuid4 and runner.task_ledger.uuid.uuid4 (metadata identities only)",
                        "sys.argv[0] is the original harness path (argparse display identity only)",
                        "original tempfile.TemporaryDirectory boundary uses the same owned root for both repeats"],
        dynamic_bindings="Only expected artifact_path leaves listed per row and argv/symlink input roots. Reference-only FIFO stderr binds its input filename during relocated Python verification. Historical workspace_at_collection and all archive bytes stay literal.",
        inventory_policy="Captured bytes/modes/types/lengths. Historical capture and native replay independently compare actual OS device/inode/nlink/uid/gid/mtime and complete byte hashes before/after every command; no actual output normalization.",
        profiles="Successful reports: complete independently ordered compact ASCII JSON bytes. Domain/parser refusals: original exit-status contract, empty stdout, nonempty native diagnostics; complete historical stderr retained, never asserted to be native-identical. Non-UTF8: historical successful report retained, native exact fixed refusal.",
        business_logic_patches=[], environment={**env, "TMPDIR": "<owned run>/tmp"})
    for name, content in (("integration_observation_readonly.json", raw),
                          ("integration_observation_readonly_provenance.json", encoded(proof))):
        (run / name).write_bytes(content)
        if args.write_fixtures:
            (project / "tests/retirement/fixtures" / name).write_bytes(content)
        print(json.dumps(dict(file=name, bytes=len(content), sha256=sha(content))))


if __name__ == "__main__":
    main()
