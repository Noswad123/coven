#!/usr/bin/env python3
"""Optional full historical collection capture; never obtains native goldens.

Requires an explicit clean Git export and verifies every runner module and the
original caller/helper/native sources before importing the historical helper.
"""
import argparse
import ast
import base64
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
import tempfile
import uuid
from datetime import datetime

PIN = "a6ab8bfa27a069e21bb6126c1a40f453b5dae252"
IDS = ["native-first", "python-first", "competing", "active-ledger", "fifo-controls",
       "prepared", *["reject-" + x for x in ("hash", "stale", "owner", "roster",
       "duplicate-source", "pending", "corrupt-ledger", "symlink-output", "capacity")],
       "unsupported-native-context-profile"]


def sha(raw):
    return hashlib.sha256(raw).hexdigest()


def encoded(value):
    return (json.dumps(value, ensure_ascii=True, sort_keys=True, separators=(",", ":")) + "\n").encode()


def sources(project, historical):
    paths = subprocess.check_output(["git", "ls-tree", "-r", "--name-only", PIN], cwd=project).decode().splitlines()
    paths = [p for p in paths if (p.startswith("runner/") and p.endswith(".py"))
             or (p.startswith("src/") and p.endswith(".rs")) or p in (
                 "tests/_collection_parity.py", "tests/collection_writers.rs", "tests/_rust_parity.py")]
    result = {}
    for path in paths:
        raw = subprocess.check_output(["git", "show", f"{PIN}:{path}"], cwd=project)
        assert (historical / path).read_bytes() == raw, path
        result[path] = sha(raw)
    assert sum(p.startswith("runner/") for p in result) == 25
    assert not list(historical.rglob("*.pyc"))
    return result


def capture(historical, root):
    # Execute the original helper's nested fixture/document/setup functions
    # unchanged. Only orchestration is replaced: no native executable or frozen
    # race is used to manufacture historical expected protocol bytes.
    sys.path.insert(0, str(historical))
    path = historical / "tests/_collection_parity.py"
    spec = importlib.util.spec_from_file_location("historical_collection", path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    namespace = dict(vars(module), root=root)
    syntax = ast.parse(path.read_bytes(), filename=str(path))
    main = next(n for n in syntax.body if isinstance(n, ast.FunctionDef) and n.name == "main")
    names = {"invoke", "snapshot", "fixture", "document", "args", "python", "golden"}
    definitions = [n for n in ast.walk(main) if isinstance(n, ast.FunctionDef) and n.name in names]
    assert {n.name for n in definitions} == names
    exec(compile(ast.Module(body=definitions, type_ignores=[]), str(path), "exec"), namespace)
    fixture, document, invoke = (namespace[n] for n in ("fixture", "document", "invoke"))
    handoffs, coven, attempts = module.handoffs, module.coven, module.task_attempts

    # Exact metadata-provider patch targets, never business functions. Restarted
    # per child, so repeated captures have identical UUID/time bytes.
    counter = 0

    def uuid4():
        nonlocal counter
        counter += 1
        return uuid.UUID(int=(counter | (4 << 76) | (2 << 62)))

    class Clock(datetime):
        @classmethod
        def now(cls, tz=None):
            return cls(2026, 1, 2, 3, 4, 5, tzinfo=tz)

    uuid.uuid4 = uuid4
    coven.datetime = Clock
    attempts.datetime = Clock
    blobs, rows = {}, []

    def blob(raw):
        key = sha(raw)
        blobs[key] = base64.b64encode(raw).decode()
        return key

    def tree(workspace):
        result = []
        for p in [workspace, *sorted(workspace.rglob("*"))]:
            m = p.lstat()
            entry = dict(path=p.relative_to(workspace).as_posix(), mode=stat.S_IMODE(m.st_mode))
            if stat.S_ISLNK(m.st_mode):
                entry.update(kind="symlink", target=os.readlink(p))
            elif stat.S_ISDIR(m.st_mode):
                entry.update(kind="directory")
            elif stat.S_ISREG(m.st_mode):
                entry.update(kind="file", blob=blob(p.read_bytes()))
            elif stat.S_ISFIFO(m.st_mode):
                entry.update(kind="fifo")
            else:
                raise AssertionError(p)
            result.append(entry)
        return result

    def cli(argv):
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            try:
                code = coven.main(list(map(str, argv)))
            except SystemExit as failure:
                code = failure.code
        return dict(code=code, stdout=out.getvalue(), stderr=err.getvalue(),
                    stdout_sha256=sha(out.getvalue().encode()), stderr_sha256=sha(err.getvalue().encode()))

    def row(identity, workspace, doc, *, profile=False):
        before = namespace["snapshot"](workspace)
        item = dict(id=identity, workspace=str(workspace), source=blob(doc[0].read_bytes()),
                    digest=doc[1], revision=doc[2], input=tree(workspace))
        reference = cli(namespace["args"](workspace, doc))
        item["reference"] = reference
        item["output"] = tree(workspace)
        if reference["code"] == 0:
            result = json.loads(reference["stdout"])
            artifact = Path(result["artifact_path"])
            metadata = artifact.stat()
            identity_, expected = namespace["golden"](workspace, doc)
            assert result["publication"] == "created" and result["collection_id"] == identity_
            assert artifact.read_bytes() == expected and stat.S_IMODE(metadata.st_mode) == 0o600
            replay = namespace["python"](workspace, doc)
            assert replay == {**result, "publication": "existing"}
            assert (metadata.st_ino, metadata.st_mtime_ns) == (artifact.stat().st_ino, artifact.stat().st_mtime_ns)
            assert handoffs.inspect(workspace, identity_)["handoff"] == handoffs.validate_file(doc[0])["handoff"]
            after = namespace["snapshot"](workspace)
            assert all(after[key] == value for key, value in before.items())
            assert all(key == "state/.workspace.lock" or key.startswith("output/handoffs") for key in set(after) - set(before))
            item.update(archive=blob(expected), replay=replay, inspect=handoffs.inspect(workspace, identity_),
                        validation=handoffs.validate_file(doc[0]))
        else:
            after = namespace["snapshot"](workspace)
            assert all(after[key] == value for key, value in before.items())
            assert set(after) - set(before) <= ({"state/.workspace.lock"} if identity == "reject-capacity" else set())
        item["native_input"] = item["output"] if profile else item["input"]
        item["native_code"] = 1 if profile else reference["code"]
        if profile:
            assert reference["code"] == 0
            item["native_error"] = "unsupported_json_array_profile"
        rows.append(item)
        return item

    for identity, filename in (("native-first", "worker-True.json"), ("python-first", "worker-False.json"), ("competing", "competing.json")):
        workspace = fixture(identity)
        row(identity, workspace, document(workspace, filename))
    workspace = fixture("active-ledger")
    revision = coven.read_task_snapshot(workspace)[0]
    invoke("state", "import-tasks", workspace, "--expect-revision", revision, "--json")
    doc = document(workspace, "active.json")
    (workspace / "state/tasks.json").write_text("bad projection must remain")
    for name, text in (("execution", "bad unrelated execution"), ("actions", "bad unrelated action")):
        (workspace / f"state/{name}").mkdir()
        (workspace / f"state/{name}/control.json").write_text(text)
    row("active-ledger", workspace, doc)
    for name in ("state/tasks.json", "state/execution/control.json", "state/actions/control.json"):
        p = workspace / name
        p.unlink()
        os.mkfifo(p)
    # The original FIFO case is an existing replay, not a new publication.
    before = namespace["snapshot"](workspace)
    item = dict(id="fifo-controls", workspace=str(workspace), source=blob(doc[0].read_bytes()),
                digest=doc[1], revision=doc[2], input=tree(workspace))
    item["reference"] = cli(namespace["args"](workspace, doc))
    assert item["reference"]["code"] == 0 and namespace["snapshot"](workspace) == before
    item.update(output=tree(workspace), native_input=item["input"], native_code=0,
                archive=rows[-1]["archive"], replay=json.loads(item["reference"]["stdout"]))
    rows.append(item)

    workspace = fixture("prepared")
    doc = document(workspace, "prepared.json")
    invoke("execution", "enable", workspace, "--expect-execution-revision", attempts.DISABLED, "--request-id", "enable", "--json")
    invoke("execution", "enroll", workspace, "task", "--expect-execution-revision", attempts.Store(workspace).read().revision,
           "--expect-tasks-revision", doc[2], "--request-id", "enroll", "--json")
    intent = root / "intent.json"
    intent.write_text(json.dumps({"schema_version": 1, "kind": "task-intent", "task_id": "task", "owner": "operator",
                                  "acceptance_criteria": [{"id": "review", "text": "Not fulfilled by collection"}]}))
    invoke("task", "attempt", "prepare", workspace, "task", "--intent", intent,
           "--expect-execution-revision", attempts.Store(workspace).read().revision,
           "--expect-tasks-revision", doc[2], "--request-id", "prepare", "--json")
    item = row("prepared", workspace, doc)
    item["assignment_refusal"] = cli(["task", "assign", workspace, "task", "operator"])
    assert item["assignment_refusal"]["code"] == 1
    for mode in ("hash", "stale", "owner", "roster", "duplicate-source", "pending", "corrupt-ledger", "symlink-output", "capacity"):
        workspace = fixture("reject-" + mode)
        doc = document(workspace, mode + ".json")
        if mode == "hash":
            doc = (doc[0], "0" * 64, doc[2])
        elif mode == "stale":
            (workspace / "state/tasks.json").write_text("[]")
        elif mode == "owner":
            value = json.loads(doc[0].read_bytes())
            value["task"]["owner"] = "other"
            doc[0].write_text(json.dumps(value))
            doc = (doc[0], handoffs.validate_file(doc[0])["handoff_sha256"], doc[2])
        elif mode == "roster":
            p = workspace / "coven.json"
            value = json.loads(p.read_bytes())
            value["agents"] = ["other"]
            p.write_text(json.dumps(value))
        elif mode == "duplicate-source":
            p = workspace / "state/tasks.json"
            p.write_bytes(p.read_bytes().replace(b'"id":"task"', b'"id":"task","id":"task"'))
            doc = document(workspace, mode + ".json")
        elif mode == "pending":
            (workspace / "state/task-ledger").mkdir()
        elif mode == "corrupt-ledger":
            (workspace / "state/task-authority.json").write_text("null")
        elif mode == "symlink-output":
            (workspace / "output/handoffs").symlink_to(root / "missing")
        else:
            folder = workspace / "output/handoffs"
            folder.mkdir()
            for index in range(255):
                (folder / f".handoff-{index}.tmp").write_text("")
        item = row("reject-" + mode, workspace, doc)
        assert item["native_code"] == 1
    workspace = fixture("unsupported-native-context-profile")
    p = workspace / "state/tasks.json"
    value = json.loads(p.read_bytes())
    value[0]["extra"]["array"] = [0] * 65537
    p.write_text(json.dumps(value))
    row(IDS[-1], workspace, document(workspace, "limited-context.json"), profile=True)
    assert [r["id"] for r in rows] == IDS
    return dict(schema_version=1, historical_commit=PIN, captured_root=str(root), cases=rows, blobs=blobs,
                original_summary={"native_python_collection_cases": 16, "native_task_or_runtime_mutations": False})


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--historical-root", required=True, type=Path)
    parser.add_argument("--check", action="store_true")
    parser.add_argument("--child", type=Path, help=argparse.SUPPRESS)
    args = parser.parse_args()
    assert sys.version_info[:3] == (3, 14, 8) and sys.flags.isolated and sys.dont_write_bytecode
    project = Path(__file__).resolve().parents[1]
    historical = args.historical_root.resolve(strict=True)
    assert historical != project and not historical.is_relative_to(project)
    pins = sources(project, historical)
    if args.child:
        print(encoded(capture(historical, args.child)).decode(), end="")
        return
    destination = project / "tests/retirement/fixtures"
    corpus_path = destination / "integration_tasks_collection.json"
    provenance_path = destination / "integration_tasks_collection_provenance.json"
    if args.check:
        raw = corpus_path.read_bytes()
        provenance = json.loads(provenance_path.read_bytes())
        assert provenance["source_sha256"] == pins
        assert provenance["capture_tool_sha256"] == sha(Path(__file__).read_bytes())
        assert provenance["corpus_sha256"] == sha(raw)
        corpus = json.loads(raw)
        assert [r["id"] for r in corpus["cases"]] == IDS == provenance["ordered_ids"]
        for key, data in corpus["blobs"].items():
            assert sha(base64.b64decode(data, validate=True)) == key
        for row_ in corpus["cases"]:
            for channel in ("stdout", "stderr"):
                assert sha(row_["reference"][channel].encode()) == row_["reference"][channel + "_sha256"]
        print("16 historical collection cases: full input/output bytes, streams, source pins verified")
        return
    cache = Path(os.environ.get("XDG_CACHE_HOME", Path.home() / ".cache")) / "agent-test-runs"
    assert cache.is_dir() and shutil.disk_usage(cache).free > 1024 ** 3
    assert subprocess.check_output(["stat", "-f", "-c", "%T", str(cache)]).strip() not in (b"tmpfs", b"ramfs")

    def interrupted(signum, frame):
        raise KeyboardInterrupt(signum)

    signal.signal(signal.SIGINT, interrupted)
    signal.signal(signal.SIGTERM, interrupted)
    with tempfile.TemporaryDirectory(prefix="integration-collection-capture-", dir=cache) as temporary:
        run = Path(temporary)
        root = run / "capture"
        results = []
        for repeat in range(2):
            root.mkdir()
            env = dict(PATH="/usr/bin:/bin", LANG="C.UTF-8", LC_ALL="C.UTF-8", HOME=str(run), TMPDIR=str(run),
                       COVEN_MULTIPLEXER="", PYTHONINTMAXSTRDIGITS="4300")
            child = subprocess.Popen([sys.executable, "-I", "-B", str(Path(__file__).resolve()),
                                      "--historical-root", str(historical), "--child", str(root)],
                                     cwd=historical, env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, start_new_session=True)
            try:
                out, err = child.communicate(timeout=120)
                assert child.returncode == 0, err.decode()
                results.append(out)
            finally:
                if child.poll() is None:
                    os.killpg(child.pid, signal.SIGKILL)
                child.wait()
            shutil.rmtree(root)
        assert results[0] == results[1], "historical capture is not repeat-equivalent"
        raw = results[0]
        provenance = dict(historical_commit=PIN, source_sha256=pins, ordered_ids=IDS, counted_cases=16,
                          corpus_sha256=sha(raw), capture_tool_sha256=sha(Path(__file__).read_bytes()),
                          interpreter=dict(version=sys.version, sha256=sha(Path(sys.executable).read_bytes()), isolated=True, bytecode=False),
                          metadata_patches=["uuid.uuid4", "runner.coven.datetime", "runner.task_attempts.datetime"],
                          repeated_capture_identical=True,
                          captured_fields="Full file bytes, types, modes, symlink targets, CLI stdout/stderr/status, SDK replay, archive and readback; original OS inode/mtime guards executed historically and repeated natively",
                          bindings="Only payload.workspace_at_collection and result.artifact_path bind native root. Recompute collection SHA from captured payload bytes with exact root-string replacement; all handoff/task digests and opaque authority bytes remain literal.",
                          interoperability_disposition="Parent explicitly approves historical-only Python interop. Current independent libc flock/hard-link writer publishes pinned protocol bytes in both orders and real concurrent CAS; no frozen race outcomes and no claim of live Python qualification.",
                          native_profile="65537-item extension: Python accepts and publishes; native rejects unsupported_json_array_profile without effects, including the existing Python archive.",
                          uncounted_guards=["exact IDs/archive bytes/mode0600", "existing same inode/mtime", "all original namespace bytes/stat tuples unchanged", "new paths only lock/handoff archive", "inspect equals validation", "one concurrent archive and created/existing", "active authority ignores poisoned and FIFO projections/control", "prepared completed claim does not release reservation", "deterministic failures before lock except capacity", "native array bound refuses with no effects"])
        # Generated evidence, not hand-authored source edits.
        corpus_path.write_bytes(raw)
        provenance_path.write_bytes(encoded(provenance))
        print(f"16 complete historical cases captured twice; corpus SHA-256 {sha(raw)}")
    print("owned capture children reaped and run directory removed")


if __name__ == "__main__":
    main()
