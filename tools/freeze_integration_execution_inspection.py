#!/usr/bin/env python3
"""Full inspection CLI capture from an explicit bytecode-free a6ab8bf archive.

Python 3.14.8 -I -B and disk-backed TMPDIR are required. Never executes a
candidate. Native-only guard argv comes from the pinned original AST, not from
running Python writers. Private Python seams receive explicit historical-only
dispositions and retain their corresponding native owner gate names.
"""
import argparse
import ast
import base64
from collections import Counter
from contextlib import ExitStack, redirect_stdout
from datetime import datetime
import hashlib
import importlib
import inspect
import io
import json
import os
from pathlib import Path
import re
import signal
import stat
import subprocess
import sys
import tempfile
from unittest.mock import patch
import uuid

PIN = "a6ab8bfa27a069e21bb6126c1a40f453b5dae252"
DRIVER = "tests/_execution_inspection_parity.py"
COUNTS = {"routes": 405, "precedence": 8, "export_independence": 24, "busy_lock": 1,
          "parser": 58, "filter": 5, "selectors": 3, "native_profile_refusals": 30}
SEAMS = {
    "second-read-outside-catch": ["execution::inspection::tests::second_read_is_hard_and_precedes_lock"],
    "disabled-under-lock": ["execution::inspection::tests::locked_reread_disabled_transition_never_captures_source"],
    "coordination-reclassify": ["execution::inspection::tests::failed_locked_reread_reclassifies_nonactive_once"],
    "fresh-raw-not-loaded-projection": ["execution::source::tests::independent_snapshot_observation_pairs_fresh_tasks_and_revision",
                                        "execution::inspection::tests::successful_borrowed_capture_is_the_only_coordinated_result"],
    "invalid-filter-still-captures-source": ["execution::inspection::tests::selectors_and_filter_preserve_preflight_order"],
}
HANDLERS = {"command_execution_inspect": "execution", "command_attempt_list": "list",
            "command_attempt_inspect": "attempt", "command_graph_inspect": "graph", "command_graph_export": "export"}


def encoded(value):
    return (json.dumps(value, ensure_ascii=True, sort_keys=True, separators=(",", ":")) + "\n").encode("ascii")


def sha(raw):
    return hashlib.sha256(raw).hexdigest()


class Capture:
    def __init__(self):
        self.blobs, self.nodes, self.trees, self.files = {}, {}, {}, {}
        self.cases, self.seams, self.guards = [], [], []
        self.root = None
        self.bindings = {"outputs": {}, "runtime_files": {}}

    def blob(self, raw):
        key = sha(raw)
        if key not in self.blobs:
            segments, offset = [], 0
            for match in re.finditer(rb"(?P<unit>\\u007f|null,|[ xws0\x00\x7f])(?P=unit){63,}", raw):
                if match.start() > offset:
                    segments.append({"literal": base64.b64encode(raw[offset:match.start()]).decode()})
                unit = match.group("unit")
                segments.append({"repeat": base64.b64encode(unit).decode(), "count": len(match[0]) // len(unit)})
                offset = match.end()
            if offset < len(raw):
                segments.append({"literal": base64.b64encode(raw[offset:]).decode()})
            check = b"".join(base64.b64decode(item["literal"]) if "literal" in item else
                             base64.b64decode(item["repeat"]) * item["count"] for item in segments)
            assert check == raw
            self.blobs[key] = {"bytes": len(raw), "segments": segments}
        return key

    def argument(self, value):
        text = str(value)
        if text == str(self.root):
            return {"root_relative": ""}
        if text.startswith(str(self.root) + "/"):
            return {"root_relative": text[len(str(self.root)) + 1:]}
        return {"literal": text}

    def output(self, raw, identity, stream):
        assert b"${ROOT}" not in raw
        self.bindings["outputs"][identity + "/" + stream] = {"bytes": len(raw), "sha256": sha(raw)}
        return raw.replace(str(self.root).encode(), b"${ROOT}")

    def runtime(self, path, raw):
        workspace = path.parent.parent
        kind = workspace.name.removeprefix("profile-runtime-")
        encoding = {"input": "ascii", "utf8-bom": "utf-8-sig", "utf16": "utf-16"}[kind]
        text = raw.decode(encoding)
        value, end = json.JSONDecoder().raw_decode(text)
        info = workspace.stat()
        assert value == {"version": 1, "action": "runtime_launch", "workspace_id": "a" * 32, "epoch_id": "b" * 32,
                         "location": {"root": str(workspace), "device": info.st_dev, "inode": info.st_ino}, "head": None, "claims": {}}
        assert text[end:] == (" " * (8 * 1024**2) if kind == "input" else "")
        template = text
        for old, new in ((json.dumps(str(workspace)), "${WORKSPACE_JSON}"),
                         ('"device": ' + str(info.st_dev), '"device": ${DEVICE}'),
                         ('"inode": ' + str(info.st_ino), '"inode": ${INODE}')):
            assert template.count(old) == 1
            template = template.replace(old, new)
        expanded = template.replace("${WORKSPACE_JSON}", json.dumps(str(workspace))).replace("${DEVICE}", str(info.st_dev)).replace("${INODE}", str(info.st_ino)).encode(encoding)
        assert expanded == raw
        relative = str(path.relative_to(self.root))
        self.bindings["runtime_files"][relative] = {"root": str(workspace), "device": info.st_dev, "inode": info.st_ino,
                                                   "bytes": len(raw), "sha256": sha(raw)}
        return {"template": self.blob(template.encode("ascii")), "encoding": encoding,
                "workspace": str(workspace.relative_to(self.root)), "kind": kind}

    def tree(self):
        entries = []

        def visit(path):
            metadata = path.lstat()
            entry = {"path": str(path.relative_to(self.root)) if path != self.root else "", "mode": stat.S_IMODE(metadata.st_mode)}
            if stat.S_ISLNK(metadata.st_mode):
                entry.update(kind="symlink", target=self.argument(os.readlink(path)))
            elif stat.S_ISDIR(metadata.st_mode):
                entry["kind"] = "directory"
            elif stat.S_ISREG(metadata.st_mode):
                entry["kind"] = "file"
                identity = (metadata.st_dev, metadata.st_ino, metadata.st_size, metadata.st_mtime_ns, metadata.st_ctime_ns)
                if identity not in self.files:
                    raw = path.read_bytes()
                    if path.name == "runtime-launch-control.json" and path.parent.parent.name.startswith("profile-runtime-"):
                        self.files[identity] = {"runtime": self.runtime(path, raw)}
                    else:
                        self.files[identity] = {"blob": self.blob(raw)}
                entry.update(self.files[identity])
            else:
                assert stat.S_ISFIFO(metadata.st_mode)
                entry["kind"] = "fifo"
            key = sha(encoded(entry))
            self.nodes[key] = entry
            entries.append(key)
            if entry["kind"] == "directory":
                for child in sorted(path.iterdir()):
                    visit(child)

        visit(self.root)
        key = sha(encoded(entries))
        self.trees[key] = entries
        return key


def capture(root):
    sys.path[:0] = [str(root / "tests"), str(root)]
    sys.set_int_max_str_digits(4300)
    from runner import task_attempts as v1, execution_v2 as v2, coven
    h = importlib.import_module("_execution_inspection_parity")
    cap = Capture()
    active, seam = None, None
    mon, tool = sys.monitoring, sys.monitoring.PROFILER_ID
    mon.use_tool_id(tool, "integration-execution-inspection")
    registered = []

    def handler_spec(name, args):
        spec = {"kind": HANDLERS[name], "json": args.json}
        if name == "command_graph_inspect":
            spec["items"] = [cap.argument(item) for item in args.items]
        elif name in ("command_attempt_inspect", "command_graph_export"):
            selector = args.attempt_id if name == "command_attempt_inspect" else args.graph_revision
            spec["items"] = [cap.argument(args.workspace), cap.argument(selector)]
        else:
            spec["workspace"] = cap.argument(args.workspace)
            if name == "command_attempt_list":
                spec["task"] = args.task
        return spec

    def start(code, offset):
        nonlocal active, seam
        frame = sys._getframe(1)
        local = frame.f_locals
        if code is h.Suite.check.__code__:
            assert active is None and seam is None
            cap.root = local["self"].root
            row = {"id": local["name"], "argv": [cap.argument(arg) for arg in local["args"]], "cwd": cap.argument(local["cwd"]),
                   "code": local["code"], "category": "native_profile_refusals" if local["profile"] else local["category"],
                   "profile": local["profile"], "diagnostic": local["diagnostic"], "contains": local["contains"],
                   "compact": any(str(arg) in ("--json", "--js", "--j") for arg in local["args"]),
                   "before": cap.tree(), "hold_lock": local["name"] in ("busy-inspect", "busy-export"), "sdk": None,
                   "stdin": cap.blob(b""), "environment": {**{key: value for key, value in h.ENV.items() if key != "TMPDIR"},
                                                          "TMPDIR": {"fixture_parent_relative": ""}}}
            active = row
            cap.cases.append(row)
        elif code.co_qualname == "oracle_seams.<locals>.check":
            row = {"id": local["name"], "before": cap.tree(), "callback_source": cap.blob(inspect.getsource(local["callback"]).encode()),
                   "disposition": "historical Python-only fault characterization; native owner unit gates retained, not current native injection coverage",
                   "native_owner_gates": SEAMS[local["name"]]}
            seam = row
            cap.seams.append(row)
        elif code.co_name in HANDLERS and active is not None:
            active["sdk"] = handler_spec(code.co_name, local["args"])

    def returned(code, offset, value):
        nonlocal active, seam
        frame = sys._getframe(1)
        if code is h.python_cli.__code__:
            if active is not None:
                exit_code, out, err = value
                active["python_exit"] = exit_code
                out = cap.output(out, active["id"], "stdout")
                err = cap.output(err, active["id"], "stderr")
                active["stdout"], active["stderr"] = cap.blob(out), cap.blob(err)
                if exit_code == 0 and out.startswith(b"{"):
                    parsed = v1._json(out)
                    active["canonical"] = cap.blob(v1.canonical(parsed))
                    active["diagnostic_paths"] = h.diagnostic_paths(parsed) if active["diagnostic"] else []
            elif seam is not None:
                exit_code, out, err = value
                seam["cli_observation"] = {"exit": exit_code, "stdout": cap.blob(out), "stderr": cap.blob(err)}
        elif code is h.Suite.check.__code__:
            active["after"] = cap.tree()
            assert active["before"] == active["after"]
            assert active["python_exit"] == active["code"]
            active = None
        elif code.co_qualname == "oracle_seams.<locals>.check":
            seam["after"] = cap.tree()
            assert seam["before"] == seam["after"]
            seam = None
        elif code is h.parser_cases.__code__:
            # Execute only the exact pinned read-only setup expressions and
            # evaluate the original argv tuple. Never execute the writer loop.
            local = dict(frame.f_locals)
            source = inspect.getsource(h.parser_cases)
            tree = ast.parse(source)
            branch = next(node for node in ast.walk(tree) if isinstance(node, ast.If) and ast.unparse(node.test) == "not s.oracle_only")
            setup = ast.Module(body=branch.body[:3], type_ignores=[])
            exec(compile(setup, "pinned-inspection-guard-setup", "exec"), h.__dict__, local)
            loop = branch.body[3]
            assert isinstance(loop, ast.For)
            arguments = eval(compile(ast.Expression(loop.iter), "pinned-inspection-guard-argv", "eval"), h.__dict__, local)
            assert len(arguments) == 8
            before = cap.tree()
            for index, args in enumerate(arguments, 1):
                cap.guards.append({"id": f"authoring_no_effects_guards/{index}",
                                   "argv": [cap.argument(arg) for arg in [*args, "--invalid-authoring-guard"]],
                                   "cwd": cap.argument(local["active"]), "before": before, "after": before,
                                   "stdin": cap.blob(b""), "source_expression_sha256": sha(ast.get_source_segment(source, loop.iter).encode()),
                                   "disposition": "original native-only branch; must execute actual native CLI and assert nonzero/empty stdout/no effects"})
            assert before == cap.tree()

    def register(code):
        registered.append(code)
        mon.set_local_events(tool, code, mon.events.PY_START | mon.events.PY_RETURN)

    mon.register_callback(tool, mon.events.PY_START, start)
    mon.register_callback(tool, mon.events.PY_RETURN, returned)
    for function in (h.Suite.check, h.python_cli, h.parser_cases):
        register(function.__code__)
    for item in h.oracle_seams.__code__.co_consts:
        if inspect.iscode(item) and item.co_name == "check":
            register(item)
    for name in HANDLERS:
        register(getattr(coven, name).__code__)
    ids = iter(range(1, 10**9))
    fixed = datetime.fromisoformat("2026-11-02T01:02:03.123456+00:00")

    class Clock(datetime):
        @classmethod
        def now(cls, tz=None):
            return fixed

    output = io.StringIO()
    with ExitStack() as stack:
        stack.enter_context(patch.object(v1.uuid, "uuid4", side_effect=lambda: uuid.UUID(int=next(ids))))
        for module in (v1, v2, coven):
            stack.enter_context(patch.object(module, "datetime", Clock))
        stack.enter_context(patch.object(sys, "argv", [str(root / DRIVER), "--binary", "/not-invoked", "--oracle-only"]))
        stack.enter_context(redirect_stdout(output))
        try:
            assert not h.main()
        finally:
            for code in registered:
                mon.set_local_events(tool, code, 0)
            mon.register_callback(tool, mon.events.PY_START, None)
            mon.register_callback(tool, mon.events.PY_RETURN, None)
            mon.free_tool_id(tool)
    summary = json.loads(output.getvalue())
    assert not summary["failures"] and summary["cli_cases"] == 534 and summary["cases"] == 539
    assert dict(Counter(row["category"] for row in cap.cases)) == COUNTS
    assert set(row["id"] for row in cap.seams) == set(SEAMS) and len(cap.seams) == 5
    assert len(cap.guards) == 8
    cap.bindings["root"] = str(cap.root)
    corpus = {"schema_version": 1, "historical_commit": PIN, "cases": cap.cases, "seams": cap.seams, "guards": cap.guards,
              "blobs": cap.blobs, "nodes": cap.nodes, "trees": cap.trees, "counts": COUNTS,
              "diagnostics": {key: sorted(value) for key, value in h.DIAGNOSTICS.items()}, "missing_lock": h.MISSING_LOCK,
              "summary": summary, "summary_stdout": cap.blob(output.getvalue().encode("ascii")),
              "effects": "complete root namespace, regular bytes, symlink targets, FIFO identity, modes, runtime inodes and mtimes unchanged; absent locks remain absent"}
    return {"corpus": corpus, "bindings": cap.bindings}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--historical-root", required=True, type=Path)
    parser.add_argument("--child", action="store_true", help=argparse.SUPPRESS)
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args()
    assert sys.version_info[:3] == (3, 14, 8) and sys.flags.isolated and sys.dont_write_bytecode
    project = Path(__file__).resolve().parents[1]
    root = args.historical_root.resolve(strict=True)
    assert not root.is_relative_to(project) and not (root / ".git").exists()
    assert os.environ.get("TMPDIR")
    paths = subprocess.check_output(["git", "ls-tree", "-r", "--name-only", PIN, "runner", "src", "tests", "tools"], cwd=project).decode().splitlines()
    paths = [path for path in paths if "__pycache__" not in path and not path.endswith(".pyc")
             and (path.startswith(("runner/", "src/")) or path.endswith((".py", ".rs")))]
    pins = {}
    for path in paths:
        raw = subprocess.check_output(["git", "show", f"{PIN}:{path}"], cwd=project)
        assert (root / path).read_bytes() == raw, path
        pins[path] = sha(raw)
    assert sum(path.startswith("runner/") and path.endswith(".py") for path in pins) == 25
    assert not list(root.rglob("*.pyc"))
    for subtree in ("runner", "tests"):
        assert {str(path.relative_to(root)) for path in (root / subtree).rglob("*.py")} == {
            path for path in pins if path.startswith(subtree + "/") and path.endswith(".py")}
    if args.child:
        sys.stdout.buffer.write(encoded(capture(root)))
        return
    env = {"PATH": "/usr/bin", "LANG": "C.UTF-8", "TMPDIR": os.environ["TMPDIR"]}
    repeats = []
    with tempfile.TemporaryDirectory(prefix="inspection-capture-", dir=env["TMPDIR"]) as temporary:
        for repeat in range(2):
            work = Path(temporary) / str(repeat)
            work.mkdir()
            child = subprocess.Popen([sys.executable, "-I", "-B", str(Path(__file__).resolve()), "--historical-root", str(root), "--child"],
                                     cwd=root, env={**env, "TMPDIR": str(work)}, stdout=subprocess.PIPE, stderr=subprocess.PIPE, start_new_session=True)
            try:
                out, err = child.communicate(timeout=1200)
                assert child.returncode == 0 and not err, (child.returncode, err.decode(errors="replace"))
                repeats.append(json.loads(out))
            finally:
                try:
                    os.killpg(child.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                child.wait()
        if repeats[0]["corpus"] != repeats[1]["corpus"]:
            differences = [(left["id"], {key: [left.get(key), right.get(key)] for key in left.keys() | right.keys() if left.get(key) != right.get(key)})
                           for left, right in zip(repeats[0]["corpus"]["cases"], repeats[1]["corpus"]["cases"]) if left != right]
            raise AssertionError(("repeat mismatch", str(differences[:1])[:6000]))
    payload = encoded(repeats[0]["corpus"])
    corpus = repeats[0]["corpus"]
    proof = {"schema_version": 1, "historical_commit": PIN, "source_sha256": pins, "corpus_sha256": sha(payload),
             "capture_tool_sha256": sha(Path(__file__).read_bytes()), "case_ids": [row["id"] for row in corpus["cases"]],
             "seam_ids": [row["id"] for row in corpus["seams"]], "guard_ids": [row["id"] for row in corpus["guards"]],
             "counts": COUNTS, "repeats": 2, "complete_bound_capture_equal": True, "bindings": [repeat["bindings"] for repeat in repeats],
             "interpreter": {"version": sys.version, "sha256": sha(Path(sys.executable).read_bytes()), "isolated": True, "bytecode": False},
             "mocks": "Only uuid.uuid4 and task_attempts/execution_v2/coven datetime.now metadata; all original assertions/read-only syscall barriers and private seam characterizations execute unmodified.",
             "bindings_contract": "Expected-side root paths only; three validated runtime-control location root/device/inode slots with original encoding/padding retained. Source byte hashes per repeat reconstruct exactly.",
             "native_only_guards": "Original AST read-only setup and argv tuple evaluated, no Python writers or candidate invoked; actual native CLI guards mandatory at runtime.",
             "private_seams": "Historical-only qualification, not native injection. Corresponding native unit tests remain source-owned and required in parent gate.",
             "candidate_outputs_used": False}
    base = project / "tests/retirement/fixtures/integration_execution_inspection"
    for suffix, data in ((".json", payload), ("_provenance.json", encoded(proof))):
        path = Path(str(base) + suffix)
        if args.check:
            old = path.read_bytes()
            if suffix == ".json":
                assert old == data
            else:
                previous = json.loads(old)
                assert {key: value for key, value in previous.items() if key != "bindings"} == {key: value for key, value in proof.items() if key != "bindings"}
        else:
            path.write_bytes(data)
    print(json.dumps({"corpus_sha256": sha(payload), "bytes": len(payload), "cli_cases": len(corpus["cases"]), "seams": len(corpus["seams"]),
                      "native_only_guards": len(corpus["guards"]), "counts": COUNTS, "source_pins": len(pins), "sdk_cases": sum(row["sdk"] is not None for row in corpus["cases"])}))


if __name__ == "__main__":
    def interrupted(signum, _frame):
        raise KeyboardInterrupt(signum)

    signal.signal(signal.SIGTERM, interrupted)
    main()
