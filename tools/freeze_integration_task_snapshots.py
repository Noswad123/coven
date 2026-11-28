#!/usr/bin/env python3
"""Optional, explicit-pin historical task snapshot capture; never native goldens."""
import argparse
import base64
import contextlib
import hashlib
import importlib.util
import io
import json
import os
from pathlib import Path
import re
import shutil
import signal
import stat
import subprocess
import sys
import tempfile
import uuid

PIN = "a6ab8bfa27a069e21bb6126c1a40f453b5dae252"
TOKEN = "__TASK_SNAPSHOTS_ROOT__"
HELPER = "tests/_task_snapshot_parity.py"
PARENT = "tests/task_snapshots.rs"
LABELS = [
    "missing", "empty", "whitespace-crlf", "extensions-absent-owner",
    "extensions-null-owner", "extensions-unknown-owner", "extensions-notes-clock",
    "duplicate-object-keys", "case-sensitive-ids", "duplicate-task-ids", "object-root",
    "null-root", "boolean-title", "boolean-owner", "null-notes", "space-id",
    "empty-bytes", "truncated-json", "invalid-utf8", "bom",
    "nonfinite-extension", "surrogate-extension", "invalid-team",
    "duplicate-roster-alias", "boolean-version", "invalid-multiplexer",
    "invalid-command-type", "broken-toml", "null-agents", "invalid-lead",
    "invalid-checkpoint-utf8", "invalid-checkpoint-id", "exact-scalar-id-owner",
    "tool-free", "home-expansion", "empty-root", "named-user-refusal",
    "marker-before-fifo", "pending-before-fifo", "runtime-before-fifo",
    "actions-before-fifo", "dangling-marker", "ledger-over-stale-projection",
]


def sha(raw):
    return hashlib.sha256(raw).hexdigest()


def encoded(value):
    return (json.dumps(value, ensure_ascii=True, sort_keys=True, indent=2) + "\n").encode()


def tree(root):
    entries = []
    for path in [root, *sorted(root.rglob("*"))]:
        info = path.lstat()
        row = dict(path=path.relative_to(root).as_posix(), mode=stat.S_IMODE(info.st_mode),
                   mtime_ns=info.st_mtime_ns)
        if stat.S_ISLNK(info.st_mode):
            row.update(kind="symlink", target=os.readlink(path))
        elif stat.S_ISDIR(info.st_mode):
            row["kind"] = "directory"
        elif stat.S_ISFIFO(info.st_mode):
            row["kind"] = "fifo"
        else:
            assert stat.S_ISREG(info.st_mode)
            row.update(kind="file", data=base64.b64encode(path.read_bytes()).decode())
        entries.append(row)
    return entries


def capture(archive, binary):
    sys.path.insert(0, str(archive))
    spec = importlib.util.spec_from_file_location("historical_task_snapshots", archive / HELPER)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    # Only original UUID/clock metadata providers are fixed. No workflow mocks.
    counter = 0
    def fixed_uuid():
        nonlocal counter
        counter += 1
        return uuid.UUID(int=(0x12345678123442348234000000000000 + counter))
    uuid.uuid4 = fixed_uuid
    module.coven.now = lambda: "2026-01-02T03:04:05+00:00"
    rows, trees, blobs, invocations = [], {}, {}, []
    original_run = subprocess.run
    root = None

    def blob(raw):
        digest = sha(raw)
        slots, start = [], 0
        needle = str(root).encode()
        while (start := raw.find(needle, start)) >= 0:
            slots.append(start)
            start += len(needle)
        parts, end = [], 0
        pattern = rb"(?: ){128,}|(?:x){128,}|(?:9){128,}|(?:null,){128,}|(?:\"same\":0,){128,}"
        for match in re.finditer(pattern, raw):
            if match.start() > end:
                parts.append(dict(literal=base64.b64encode(raw[end:match.start()]).decode()))
            run = match.group()
            unit = next(u for u in (b" ", b"x", b"9", b"null,", b'"same":0,') if run.startswith(u))
            parts.append(dict(repeat=base64.b64encode(unit).decode(), count=len(run)//len(unit)))
            end = match.end()
        if end < len(raw):
            parts.append(dict(literal=base64.b64encode(raw[end:]).decode()))
        blobs[digest] = dict(parts=parts, length=len(raw), root_slots=slots)
        return digest

    def inventory(path):
        entries = tree(path)
        for entry in entries:
            if entry["kind"] == "file":
                raw = base64.b64decode(entry.pop("data"))
                entry["blob"] = blob(raw)
            elif entry["kind"] == "symlink" and entry["target"].startswith(str(root) + "/"):
                entry["target"] = TOKEN + entry["target"][len(str(root)):]
        raw = encoded(entries)
        trees[sha(raw)] = raw.decode()
        return sha(raw)

    pending_invocations = {}
    def trace(frame, event, value):
        nonlocal root
        if frame.f_code.co_filename == str(archive / HELPER) and frame.f_code.co_name == "invoke":
            if event == "call":
                parent = frame.f_back
                while parent.f_code.co_name != "main":
                    parent = parent.f_back
                root = parent.f_locals["root"]
                pending_invocations[id(frame)] = inventory(root)
            elif event == "return":
                invocations.append(dict(args=list(map(str, frame.f_locals["args"])), result=list(value),
                                        input=pending_invocations.pop(id(frame)), output=inventory(root)))
        return trace

    def observed_run(argv, **kwargs):
        nonlocal root
        if argv[0] != str(binary):
            return original_run(argv, **kwargs)
        caller = sys._getframe(1)
        root = caller.f_locals["root"]
        workspace = str(argv[3])
        before = inventory(root)
        previous = invocations[-1] if invocations else None
        result = original_run(argv, **kwargs)
        after = inventory(root)
        assert before == after
        ordinal = len(rows) + 1
        label = LABELS[ordinal - 1]
        category = ("snapshot" if ordinal <= 22 or ordinal == 33 else
                    "preflight" if ordinal <= 32 else "tool-free" if ordinal == 34 else
                    "root-expansion" if ordinal <= 37 else "authority-precedence" if ordinal <= 42 else
                    "active-ledger")
        python = None
        parent = caller.f_back
        if parent.f_code.co_name == "compare":
            python = [parent.f_locals[k] for k in ("status", "out", "error")]
        elif label in ("home-expansion", "empty-root"):
            python = list(parent.f_locals["expected"])
        elif label == "tool-free":
            # Same original snapshot input as the immediately preceding compare.
            python = rows[-1]["python"]
        # The original oracle for the ledger is invoked after native returns.
        row = dict(id=f"snapshot-{ordinal:02}", scenario=label, input=before,
                   output=after, workspace=workspace, cwd=str(kwargs["cwd"]),
                   home=kwargs["env"].get("HOME"), clean_path=label == "tool-free",
                   python=python, invocation=previous, native_error=None, category=category,
                   original_line=(parent.f_back if parent.f_code.co_name == "compare" else parent).f_lineno)
        if label in ("nonfinite-extension", "surrogate-extension"):
            row["native_error"] = "profile_refusal"
        codes = {"named-user-refusal": "unsupported_named_user_expansion",
                 "marker-before-fifo": "invalid_compat_json",
                 "pending-before-fifo": "unsupported_native_authority",
                 "runtime-before-fifo": "unsupported_native_authority",
                 "actions-before-fifo": "unsupported_native_authority",
                 "dangling-marker": "unsafe_archive_path"}
        row["native_error"] = codes.get(label, row["native_error"])
        rows.append(row)
        return result

    subprocess.run = observed_run
    sys.settrace(trace)
    output = io.StringIO()
    try:
        with contextlib.redirect_stdout(output):
            module.main(str(binary))
    finally:
        sys.settrace(None)
        subprocess.run = original_run
    rows[-1]["python"] = invocations[-1]["result"]
    assert len(rows) == 43 and json.loads(output.getvalue())["snapshot_cli_cases"] == 43
    guards = []
    root.mkdir()
    try:
        workspace = root / "profile limits"
        with contextlib.redirect_stdout(io.StringIO()):
            assert module.coven.main(["init", str(workspace), "--blank", "--agents", "operator"]) == 0
        task_prefix = b'[{"id":"t","title":"","status":"legacy","extra":'
        limits = [
            ("input-limit", b"[]" + b" " * (8*1024*1024 - 2), None),
            ("input-over-limit", b"[]" + b" " * (8*1024*1024 - 1), "handoff_size_limit"),
            ("integer-limit", task_prefix + b"9"*4300 + b"}]", None),
            ("integer-over-limit", task_prefix + b"9"*4301 + b"}]", "unsupported_integer_profile"),
            ("depth-over-limit", task_prefix + b"["*64 + b"0" + b"]"*64 + b"}]", "unsupported_json_depth_profile"),
            ("string-over-limit", task_prefix + b'"' + b"x"*(1024*1024+1) + b'"}]', "unsupported_json_string_profile"),
            ("array-over-limit", task_prefix + b"[" + b"null,"*65536 + b"null]}]", "unsupported_json_array_profile"),
            ("members-over-limit", task_prefix + b"{" + b'"same":0,'*16384 + b'"same":0}}]', "unsupported_json_object_profile"),
            ("nodes-over-limit", task_prefix + b"[" + b",".join(b"[" + b"null,"*65535 + b"null]" for _ in range(4)) + b"]}]", "unsupported_json_node_profile"),
            ("number-over-limit", task_prefix + b"1." + b"9"*8192 + b"}]", "unsupported_number_token_profile"),
        ]
        for label, raw, native_error in limits:
            (workspace / "state/tasks.json").write_bytes(raw)
            before = inventory(root)
            out, error = io.StringIO(), io.StringIO()
            with contextlib.redirect_stdout(out), contextlib.redirect_stderr(error):
                try:
                    code = module.coven.main(["task", "list", str(workspace), "--json"])
                except SystemExit as failure:
                    code = failure.code
            after = inventory(root)
            assert before == after
            guards.append(dict(id=label, input=before, output=after, workspace=str(workspace),
                               python=[code, out.getvalue(), error.getvalue()], native_error=native_error))
    finally:
        shutil.rmtree(root)
    def streams(value):
        canonical = None
        if value[0] == 0:
            try:
                canonical = blob(module.task_attempts.canonical(json.loads(value[1])))
            except (ValueError, UnicodeError, module.task_attempts.AttemptError):
                pass
        return dict(code=value[0], stdout=blob(value[1].encode("utf-8", "surrogatepass")),
                    stderr=blob(value[2].encode("utf-8", "surrogatepass")), canonical=canonical)
    # Raw surrogate-bearing Python stdout is an opaque byte blob, not JSON text.
    for row in rows:
        if row["python"] is not None:
            row["python"] = streams(row["python"])
        if row["invocation"] is not None and isinstance(row["invocation"]["result"], list):
            row["invocation"]["result"] = streams(row["invocation"]["result"])
    for call in invocations:
        if isinstance(call["result"], list):
            call["result"] = streams(call["result"])
    for guard in guards:
        guard["python"] = streams(guard["python"])
    return dict(schema_version=1, historical_commit=PIN, captured_root=str(root),
                cases=rows, guards=guards, trees=trees, blobs=blobs, invocations=invocations,
                original_stdout=output.getvalue(), original_stdout_sha256=sha(output.getvalue().encode()))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--historical-root", required=True, type=Path)
    parser.add_argument("--native-binary", required=True, type=Path)
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args()
    assert sys.version_info[:3] == (3, 14, 8) and sys.flags.isolated and sys.dont_write_bytecode
    project = Path(__file__).resolve().parents[1]
    archive = args.historical_root.resolve()
    # Verify EVERY original Python test, all 25 runner modules, parent, and native
    # source before importing anything from the explicit bytecode-free export.
    paths = subprocess.check_output(["git", "ls-tree", "-r", "--name-only", PIN,
                                     "runner", "tests", "src", "examples"], cwd=project).decode().splitlines()
    paths = [p for p in paths if not p.endswith(".pyc") and "__pycache__" not in Path(p).parts]
    pins = {}
    for path in paths:
        raw = subprocess.check_output(["git", "show", f"{PIN}:{path}"], cwd=project)
        assert (archive / path).read_bytes() == raw, path
        pins[path] = sha(raw)
    assert sum(p.startswith("runner/") for p in pins) == 25
    assert not list(archive.rglob("*.pyc"))
    destination = project / "tests/retirement/fixtures"
    fixture = destination / "integration_tasks_snapshots.json"
    proof = destination / "integration_tasks_snapshots_provenance.json"
    if args.check:
        corpus, provenance = json.loads(fixture.read_bytes()), json.loads(proof.read_bytes())
        assert sha(fixture.read_bytes()) == provenance["corpus_sha256"]
        assert provenance["source_sha256"] == pins
        assert provenance["capture_tool_sha256"] == sha(Path(__file__).read_bytes())
        assert [r["scenario"] for r in corpus["cases"]] == LABELS
        assert len(corpus["guards"]) == 10
        for digest, tree_json in corpus["trees"].items():
            assert sha(tree_json.encode()) == digest
        for digest, recipe in corpus["blobs"].items():
            raw = b"".join(base64.b64decode(part["literal"]) if "literal" in part else
                           base64.b64decode(part["repeat"])*part["count"] for part in recipe["parts"])
            assert len(raw) == recipe["length"] and sha(raw) == digest
            needle = corpus["captured_root"].encode()
            assert recipe["root_slots"] == [match.start() for match in re.finditer(re.escape(needle), raw)]
        for row in corpus["cases"]:
            assert row["input"] == row["output"]
            if row["python"] is not None:
                assert row["python"]["stdout"] in corpus["blobs"]
        original_parent = (archive / PARENT).read_text()
        current_parent = (project / PARENT).read_text()
        pattern = r"(?ms)^#\[test\]\nfn typed_records_keep_extensions_status_and_absent_fields\(\).*?^}\n"
        assert re.search(pattern, original_parent)[0] == re.search(pattern, current_parent)[0]
        for declaration in ("#[test]\nfn typed_records_keep_extensions_status_and_absent_fields()",
                            "#[test]\n#[cfg(unix)]\nfn snapshot_cli_preflight_authority_and_no_write_parity()"):
            assert declaration in original_parent and declaration in current_parent
        assert not (project / HELPER).exists()
        for path in (project / "tests").rglob("*"):
            if path.suffix in (".py", ".rs"):
                # These two files only pin/check the retired historical path.
                assert "_task_snapshot_parity.py" not in path.read_text() or path.name in (
                    "integration_tasks_snapshots.rs", "integration_tasks_snapshots_checks.py"), path
        print("43 ordered original snapshots, complete historical streams/trees and source pins verified")
        return
    cache = Path.home() / ".cache/agent-test-runs"
    assert cache.is_dir() and shutil.disk_usage(cache).free > 1024**3
    assert not cache.resolve().is_relative_to("/tmp") and not cache.resolve().is_relative_to("/dev/shm")
    def interrupted(signum, frame):
        raise KeyboardInterrupt(signum)
    signal.signal(signal.SIGINT, interrupted)
    signal.signal(signal.SIGTERM, interrupted)
    binary = args.native_binary.resolve()
    original_environment = dict(os.environ)
    with tempfile.TemporaryDirectory(prefix="integration-task-snapshot-capture-", dir=cache) as temporary:
        environment = dict(PATH="/usr/bin", LANG="C.UTF-8", LC_ALL="C.UTF-8", HOME=temporary,
                           TMPDIR=temporary, COVEN_MULTIPLEXER="", PYTHONINTMAXSTRDIGITS="4300")
        try:
            os.environ.clear()
            os.environ.update(environment)
            tempfile.tempdir = None
            corpus = capture(archive, binary)
            repeated = capture(archive, binary)
        finally:
            os.environ.clear()
            os.environ.update(original_environment)
            tempfile.tempdir = None
    def equivalent(item):
        root = item["captured_root"]
        def normalize(value):
            return json.loads(json.dumps(value).replace(root, TOKEN))
        def bytes_(key):
            value = item["blobs"][key]
            return b"".join(base64.b64decode(part["literal"]) if "literal" in part else
                            base64.b64decode(part["repeat"])*part["count"] for part in value["parts"])
        def streams_(value):
            if value is None:
                return None
            return dict(code=value["code"], **{slot: base64.b64encode(bytes_(value[slot]).replace(root.encode(), TOKEN.encode())).decode() for slot in ("stdout", "stderr")})
        def contents(key):
            entries = []
            for original in json.loads(item["trees"][key]):
                entry = dict(original)
                # Only OS-assigned mtimes are metadata bindings in repeat proof.
                entry.pop("mtime_ns")
                if "blob" in entry:
                    raw = bytes_(entry.pop("blob")).replace(root.encode(), TOKEN.encode())
                    entry["data"] = base64.b64encode(raw).decode()
                entries.append(entry)
            return normalize(entries)
        rows = []
        for original in item["cases"]:
            row = {k: v for k, v in original.items() if k not in ("input", "output", "invocation", "stdout_sha256")}
            row.update(input=contents(original["input"]), output=contents(original["output"]))
            row["python"] = streams_(row["python"])
            rows.append(normalize(row))
        calls = [dict(args=normalize(c["args"]), result=streams_(c["result"]),
                      input=contents(c["input"]), output=contents(c["output"])) for c in item["invocations"]]
        guards = [dict(id=g["id"], input=contents(g["input"]), output=contents(g["output"]),
                       python=streams_(g["python"]), native_error=g["native_error"]) for g in item["guards"]]
        return dict(rows=rows, guards=guards, calls=calls, stdout=item["original_stdout"])
    assert equivalent(corpus) == equivalent(repeated), "historical repeat capture differs"
    raw = encoded(corpus)
    provenance = dict(historical_commit=PIN, source_sha256=pins, corpus_sha256=sha(raw),
                      capture_tool_sha256=sha(Path(__file__).read_bytes()),
                      interpreter=sys.version, scenario_manifest=[{k: row[k] for k in ("id", "scenario", "category", "original_line")} for row in corpus["cases"]],
                      category_counts={category: sum(row["category"] == category for row in corpus["cases"]) for category in sorted({row["category"] for row in corpus["cases"]})},
                      uncounted_profile_guards=[{k: row[k] for k in ("id", "native_error")} for row in corpus["guards"]],
                      selected_runtime="herdr", repeat_equivalent=True,
                      native_assertion_binary_sha256=sha(binary.read_bytes()),
                      native_assertion_binary_role="Executes original harness native assertions only; no native result bytes/digests become goldens",
                      environment={**environment, "HOME": "owned disk-backed run", "TMPDIR": "owned disk-backed run"},
                      metadata_fix=["uuid.uuid4", "runner.coven.now"],
                      metadata_bindings="Exact original root byte offsets only; OS mtimes retained in captures and bound to freshly restored input for no-effects checks; repeat equivalence excludes only those mtime fields",
                      native_goldens=False, native_profile="Original parent refusal-only cases retain historical Python success/errors separately",
                      uncounted_guards=["every native invocation leaves the entire input tree unchanged", "initialization and import assertions", "wrong literal tilde workspace"],
                      python_authority_disposition="Six original native-only authority/root guards have no historical Python invocation; original source and explicit native error contract retained")
    fixture.write_bytes(raw)
    proof.write_bytes(encoded(provenance))
    print("captured 43 original cases; no native result bytes used as expectations")


if __name__ == "__main__":
    main()
