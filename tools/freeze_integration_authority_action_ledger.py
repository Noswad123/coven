#!/usr/bin/env python3
"""Optional full action/ledger evidence capture from an explicit verified export.

No candidate executable is run. Action's original oracle-only path is observed;
ledger's candidate subprocess boundary is recorded with its historical Python
reference and the original native-only policies. Expected-side path/stat bindings
and hashes retain exact captured preimages, including large byte recipes.
"""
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
import tarfile
import tempfile
from types import SimpleNamespace
import uuid

PIN = "a6ab8bfa27a069e21bb6126c1a40f453b5dae252"
HARNESSES = {"action": "tests/_action_parity.py", "ledger": "tests/_ledger_parity.py"}
STAMP = "2026-01-02T03:04:05+00:00"
TOKEN = re.compile(rb"(?:runtime-launch-(?:control|manifest)-v1|checkpoint-(?:scope|snapshot)-v1):[0-9a-f]{64}")
STAT = re.compile(rb'(?P<key>\\*"(?P<field>device|inode)\\*": *)(?P<number>[0-9]+)(?=[,}\s\\])')
REPEATS = re.compile(rb"x{128,}|\x7f{128,}| {128,}|1{128,}|\x00{128,}|(?:0,){128,}|(?:\\u007f){128,}")


def sha(raw):
    return hashlib.sha256(raw).hexdigest()


def b64(raw):
    return base64.b64encode(raw).decode("ascii")


def encoded(value):
    return (json.dumps(value, sort_keys=True, ensure_ascii=True, allow_nan=False,
                       separators=(",", ":")) + "\n").encode()


def canonical(value):
    return json.dumps(value, sort_keys=True, ensure_ascii=False, allow_nan=False,
                      separators=(",", ":")).encode()


class Evidence:
    def __init__(self):
        self.nodes, self.hashes = {}, {}
        self.root = None
        self.stats = {}
        self.memo = {}

    def node(self, kind, raw, **fields):
        value = dict(kind=kind, bytes=len(raw), sha256=sha(raw), **fields)
        identity = sha(encoded(value))
        self.nodes[identity] = value
        return identity

    def literal(self, raw):
        parts, at = [], 0
        for match in REPEATS.finditer(raw):
            if match.start() > at:
                parts.append(dict(literal=b64(raw[at:match.start()])))
            unit = b"\\u007f" if match[0].startswith(b"\\u007f") else b"0," if match[0].startswith(b"0,") else match[0][:1]
            parts.append(dict(repeat=b64(unit), count=len(match[0]) // len(unit)))
            at = match.end()
        if at < len(raw):
            parts.append(dict(literal=b64(raw[at:])))
        return self.node("bytes", raw, parts=parts)

    def expression(self, raw, stack=()):
        key = (sha(raw), tuple(sorted(self.stats.items())))
        if key in self.memo:
            return self.memo[key]
        if len(raw) >= 4 and raw[1:2] == b"\0" and raw[:1] in (b"{", b"["):
            text = raw.decode("utf-16-le").encode()
            identity = self.node("utf16le", raw, data=self.expression(text, stack))
            self.memo[key] = identity
            return identity
        matches = []
        if self.root:
            for match in re.finditer(re.escape(os.fsencode(self.root)), raw):
                matches.append((match.start(), match.end(), dict(root=True)))
        for match in TOKEN.finditer(raw):
            token = match[0].decode()
            if token in self.hashes:
                assert token not in stack, ("cyclic historical hash", token)
                prefix, data, checkpoint = self.hashes[token]
                child = self.expression(data, (*stack, token))
                reference = self.node("hash", match[0], data=child, prefix=prefix,
                                      checkpoint=checkpoint)
                matches.append((match.start(), match.end(), dict(ref=reference)))
        for match in STAT.finditer(raw):
            field, number = match["field"].decode(), int(match["number"])
            add = 0
            if (field, number) not in self.stats and (field, number - 2**64) in self.stats:
                add = 2**64
            if (field, number - add) in self.stats:
                path = self.stats[(field, number - add)]
                matches.append((match.start("number"), match.end("number"),
                                dict(stat=field, path=path, add=str(add), original=str(number))))
        matches.sort()
        parts, at = [], 0
        for start, end, part in matches:
            assert start >= at, ("overlapping metadata bindings", start, at)
            if start > at:
                parts.append(dict(ref=self.literal(raw[at:start])))
            parts.append(part)
            at = end
        if at < len(raw):
            parts.append(dict(ref=self.literal(raw[at:])))
        identity = self.node("concat", raw, parts=parts)
        self.memo[key] = identity
        return identity

    def inventory(self, root, held=None, bind_stats=False):
        root = Path(root)
        entries = []

        def visit(path):
            info = path.lstat()
            relative = os.fsencode(path.relative_to(root))
            entry = dict(path=b64(relative), mode=stat.S_IMODE(info.st_mode),
                         device=info.st_dev, inode=info.st_ino, mtime_ns=info.st_mtime_ns)
            if stat.S_ISDIR(info.st_mode):
                entry["kind"] = "directory"
            elif stat.S_ISREG(info.st_mode):
                data = os.pread(held[path], info.st_size, 0) if held and path in held else path.read_bytes()
                entry.update(kind="file", raw=data)
            elif stat.S_ISLNK(info.st_mode):
                entry.update(kind="symlink", raw_target=os.fsencode(os.readlink(path)))
            else:
                assert stat.S_ISFIFO(info.st_mode), path
                entry["kind"] = "fifo"
            entries.append(entry)
            if entry["kind"] == "directory":
                for child in sorted(path.iterdir()):
                    visit(child)

        visit(root)
        if bind_stats:
            self.stats = {}
            for entry in entries:
                if entry["kind"] == "directory":
                    self.stats[("inode", entry["inode"])] = entry["path"]
                    self.stats.setdefault(("device", entry["device"]), entry["path"])
        for entry in entries:
            if "raw" in entry:
                entry["data"] = self.expression(entry.pop("raw"))
            if "raw_target" in entry:
                entry["target"] = self.expression(entry.pop("raw_target"))
        return entries


def capture(root, kind):
    sys.path[:0] = [str(root), str(root / "tests")]
    spec = importlib.util.spec_from_file_location("historical_authority_readonly", root / HARNESSES[kind])
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    # Only UUID/time metadata providers; validators, workflow and IO are real.
    counter = iter(range(1, 100000))
    uuid.uuid4 = lambda: uuid.UUID(int=next(counter), version=4)
    module.coven.now = lambda: STAMP
    evidence, rows, summary, guards = Evidence(), [], None, set()
    python_errors = {}
    output = io.StringIO()
    source = (root / HARNESSES[kind]).read_text()
    assert_lines = {index for index, line in enumerate(source.splitlines(), 1) if line.lstrip().startswith("assert ")}

    def trace(frame, event, value):
        if frame.f_code.co_filename == str(root / HARNESSES[kind]) and event == "line" and frame.f_lineno in assert_lines:
            guards.add(frame.f_lineno)
        if kind == "action" and event == "exception" and frame.f_code.co_filename == str(root / HARNESSES[kind]) and frame.f_code.co_name == "check":
            if isinstance(value[1], module.storage.StorageError):
                python_errors[frame.f_locals["name"]] = str(value[1])
        if kind == "action" and event == "return":
            file = Path(frame.f_code.co_filename)
            name, data = frame.f_code.co_name, frame.f_locals
            if file == root / "runner/actions.py" and name in ("digest", "control_revision") and isinstance(value, str):
                prefix = value.rsplit(":", 1)[0] + ":"
                evidence.hashes[value] = (prefix, canonical(data["bundle" if name == "digest" else "control"]), None)
            elif file == root / "runner/checkpoints.py" and name == "_hash" and isinstance(value, str):
                evidence.hashes[value] = (value.rsplit(":", 1)[0] + ":", data["data"], data["checkpoint"])
        if kind == "action" and frame.f_code.co_filename == str(root / HARNESSES[kind]) and event == "line":
            data = frame.f_locals
            if frame.f_code.co_name == "check" and frame.f_lineno == 184:
                evidence.root = data["root"]
                tree = evidence.inventory(data["root"], data["held_readers"], bind_stats=True)
                name = data["name"]
                fatal, profile, resource = data["fatal"], data["profile"], data["resource"]
                code = profile or resource or data["native_error"]
                if fatal and code is None:
                    codes = {
                        "version-bool": "invalid_action_version", "extra-field": "invalid_action_fields",
                        "root": "action_workspace_location_changed", "device": "action_workspace_location_changed",
                        "inode": "action_workspace_location_changed", "head-missing": "invalid_action_head",
                        "head-null": "invalid_action_head", "unselected-status": "invalid_action_claim_status",
                        "unselected-report": "invalid_action_integer", "duplicate-claim": "invalid_action_claim_identity",
                        "terminal-report-mismatch": "invalid_action_claim_report", "claimed-with-report": "invalid_action_claim_report",
                        "unknown-without-ack": "invalid_action_claim_status", "null-control": "invalid_action_fields",
                        "malformed-control": "invalid_compat_json", "duplicate-control-key": "duplicate_json_key",
                        "orphan": "action_orphan_bundles", "copy-refused": "action_workspace_location_changed",
                        "move-refused": "action_workspace_location_changed"}
                    code = codes[name]
                expected = data["expected"]
                historical = evidence.expression(json.dumps(expected, ensure_ascii=True, separators=(",", ":")).encode())
                try:
                    historical_utf8 = evidence.expression(json.dumps(expected, ensure_ascii=False, separators=(",", ":")).encode())
                except UnicodeEncodeError:
                    assert name == "non-utf8-root-profile"
                    historical_utf8 = None
                if expected is not None:
                    expected = json.loads(json.dumps(expected))
                    for field, category in (("bundle_error", data["bundle_error"]), ("checkpoint_error", data["checkpoint_error"])):
                        if category is not None:
                            expected[field] = "action_bundle_missing" if category == "bundle_missing" else ("action_bundle_" if field == "bundle_error" else "action_checkpoint_") + category
                operands = data["operands"] if data["operands"] is not None else [str(data["workspace"]), data["action_id"]]
                category = "resource_refusals" if resource else "profile_refusals" if profile else "control_refusals" if fatal else "parity"
                row = dict(id=name, category=category, tree=tree,
                           workspace=evidence.expression(os.fsencode(data["workspace"])),
                           cwd=evidence.expression(os.fsencode(data["workspace"] if data["workspace"].is_dir() else data["root"])),
                           argv=[evidence.expression(os.fsencode(arg)) for arg in ["action", "inspect", *operands, "--json"]],
                           action_id=data["action_id"], python_report=historical,
                           python_report_utf8=historical_utf8,
                           python_error=evidence.expression(python_errors[name].encode()) if name in python_errors else None,
                           checkpoint_diagnostic=evidence.expression(data["checkpoint_diagnostic"].encode()) if data.get("checkpoint_diagnostic") else None,
                           python_fatal=fatal, profile=profile, resource=resource,
                           native_error=code, exit_status=None if code else 0,
                           non_root_only=name.endswith("-unavailable"),
                           retained_claim=data["retained_claim"] is not None,
                           cli_expected=None, sdk_expected=None)
                if not code:
                    row["cli_expected"] = evidence.expression((json.dumps(expected, ensure_ascii=True, separators=(",", ":")) + "\n").encode())
                    row["sdk_expected"] = evidence.expression(json.dumps(expected, ensure_ascii=False, separators=(",", ":")).encode())
                if name in ("unselected-terminal-ascii-fits", "selected-terminal-ascii-duplication"):
                    parent = frame.f_back.f_locals
                    row["guard_control_ascii"] = evidence.expression(json.dumps(parent["control"], ensure_ascii=True).encode())
                    row["guard_unselected_ascii"] = evidence.expression(json.dumps(parent["unselected"], ensure_ascii=True).encode())
                rows.append(row)
            elif frame.f_code.co_name == "main" and frame.f_lineno == 572:
                evidence.root = data["root"]
                tree = evidence.inventory(data["root"], data["held_readers"], bind_stats=True)
                for command in ("submit", "stop", "acknowledge-unknown", "prepare-runtime-launch", "enable-runtime-launch"):
                    rows.append(dict(id="cli-" + command, category="cli_refusals", tree=tree,
                                     workspace=evidence.expression(os.fsencode(data["p"].root)),
                                     cwd=evidence.expression(os.fsencode(data["root"])),
                                     argv=[evidence.expression(os.fsencode(arg)) for arg in ["action", command, "--invalid-action-option", str(data["p"].root), module.A, "--json"]],
                                     exit_status=None, stderr_contains="unexpected argument", native_error=None,
                                     non_root_only=False, cli_expected=None, sdk_expected=None))
        return trace

    if kind == "ledger":
        def boundary(argv, **kwargs):
            native = sys._getframe(1)
            assert native.f_code.co_name == "native"
            caller = native.f_back
            workspace = Path(native.f_locals["workspace"])
            global_root = Path(kwargs["cwd"])
            evidence.root = global_root
            evidence.stats = {}
            command = list(native.f_locals["command"])
            ordinal = len(rows) + 1
            print(f"ledger-{ordinal:03d}: {workspace.name}: {' '.join(command)}", file=sys.stderr)
            if caller.f_code.co_name == "compare":
                status, out, err = (caller.f_locals[key] for key in ("status", "out", "error"))
                policy = "python-comparison"
                if status == 0:
                    report = module.__dict__["ledger"]._json(out.encode())
                    if "projection" in report and "error" in report["projection"]:
                        report["projection"]["error"] = "diagnostic"
                    if "source_error" in report:
                        report["source_error"] = "diagnostic"
                    expected = evidence.expression(canonical(report))
                else:
                    expected = None
                accepted = caller.f_locals["accepted"]
                assert accepted is None or (status == 0) == accepted
                synthetic_status = status
            else:
                assert caller.f_code.co_name == "main"
                required = native.f_locals["expected"]
                synthetic_status = required
                if tuple(command) in (("state", "clear-tasks"), ("state", "export-tasks"), ("task", "remove"), ("task", "complete")):
                    status, out, err, expected, policy = None, "", "", None, "original-parser-refusal"
                else:
                    out_stream, err_stream = io.StringIO(), io.StringIO()
                    with contextlib.redirect_stdout(out_stream), contextlib.redirect_stderr(err_stream):
                        try:
                            status = module.coven.main([*command, str(workspace), "--json"])
                        except SystemExit as error:
                            status = error.code
                    out, err, expected = out_stream.getvalue(), err_stream.getvalue(), None
                    policy = "original-utf16-profile" if workspace.name == "unsupported source encoding" else "original-pending-refusal"
                    if policy == "original-utf16-profile":
                        assert status == 0 and required == 1
            try:
                view = module.ledger.LedgerStore(workspace).read()
                sdk = None if view is None else dict(revision=view.revision,
                    tasks=evidence.expression(canonical(view.tasks)), projection=evidence.expression(view.projection_bytes))
                sdk_policy = "absent" if view is None else "view"
            except (module.storage.StorageError, OSError, ValueError) as error:
                sdk, sdk_policy = None, "refusal"
            if policy == "original-utf16-profile":
                sdk_policy = "refusal"
            tree = evidence.inventory(workspace)
            rows.append(dict(id=f"ledger-{ordinal:03d}", category=policy,
                             workspace_label=workspace.name, origin_line=caller.f_lineno,
                             tree=tree, workspace=evidence.expression(os.fsencode(workspace)),
                             cwd=evidence.expression(os.fsencode(global_root)),
                             argv=[evidence.expression(os.fsencode(arg)) for arg in argv[1:]],
                             python_status=status, python_stdout=evidence.expression(out.encode()),
                             python_stderr=evidence.expression(err.encode()),
                             exit_status=synthetic_status, cli_expected=expected,
                             sdk_policy=sdk_policy, sdk=sdk,
                             require_empty_stdout=policy in ("original-pending-refusal",),
                             non_root_only=False))
            return SimpleNamespace(returncode=synthetic_status, stdout=out.encode() if policy == "python-comparison" else b"", stderr=err.encode())

        module.subprocess = SimpleNamespace(run=boundary)
    harness_file = str(root / HARNESSES[kind])
    hash_files = {str(root / "runner/actions.py"), str(root / "runner/checkpoints.py")}
    def dispatch(frame, event, value):
        if frame.f_code.co_filename == harness_file:
            return trace
        if kind == "action" and frame.f_code.co_filename in hash_files and frame.f_code.co_name in ("digest", "control_revision", "_hash"):
            return trace
        return None
    sys.settrace(dispatch)
    try:
        with contextlib.redirect_stdout(output):
            module.main(oracle_only=True) if kind == "action" else module.main("/historical-native-boundary-not-executed")
    finally:
        sys.settrace(None)
    stdout = output.getvalue()
    if kind == "action":
        summary = json.loads(stdout.split("action authority cases: ", 1)[1])
        assert summary["cli_refusals"] == 0
        summary["cli_refusals"] = 5
    else:
        summary = json.loads(stdout)
        assert summary["ledger_authority_and_corruption_cases"] == len(rows)
    counts = {}
    for row in rows:
        counts[row["category"]] = counts.get(row["category"], 0) + 1
    if kind == "action":
        assert counts == summary
    assert len({row["id"] for row in rows}) == len(rows)
    result = dict(schema_version=1, historical_commit=PIN, family=kind,
                  original_root=str(evidence.root), cases=rows, counts=counts,
                  original_summary_stdout=stdout, original_summary_sha256=sha(stdout.encode()),
                  original_assertion_lines=sorted(guards), source_assertion_lines=sorted(assert_lines),
                  nodes=evidence.nodes)
    if kind == "action":
        result["rebound_reference_cases"] = verify_action_rebinding(module, result)
    print(json.dumps(result, sort_keys=True, ensure_ascii=True, separators=(",", ":")))


def evaluate(nodes, key, root, original=False, normalized=False, memo=None):
    memo = {} if memo is None else memo
    if key in memo:
        return memo[key]
    node = nodes[key]
    kind = node["kind"]
    if kind in ("bytes", "concat"):
        parts = []
        for part in node["parts"]:
            if "literal" in part:
                value = base64.b64decode(part["literal"], validate=True)
            elif "repeat" in part:
                value = base64.b64decode(part["repeat"], validate=True) * part["count"]
            elif "ref" in part:
                value = evaluate(nodes, part["ref"], root, original, normalized, memo)
            elif "root" in part:
                value = os.fsencode(root)
            else:
                assert "stat" in part
                if original:
                    value = part["original"].encode()
                elif normalized:
                    base = 37 if part["stat"] == "device" else int(sha(base64.b64decode(part["path"]))[:12], 16)
                    value = str(base + int(part["add"])).encode()
                else:
                    info = (Path(root) / os.fsdecode(base64.b64decode(part["path"]))).stat()
                    value = str((info.st_dev if part["stat"] == "device" else info.st_ino) + int(part["add"])).encode()
            parts.append(value)
        raw = b"".join(parts)
    elif kind == "utf16le":
        raw = evaluate(nodes, node["data"], root, original, normalized, memo).decode().encode("utf-16-le")
    else:
        assert kind == "hash"
        data = evaluate(nodes, node["data"], root, original, normalized, memo)
        if node["checkpoint"] is None:
            digest = sha(data)
        else:
            parts = (node["prefix"][:-1].encode(), node["checkpoint"].encode(), data)
            digest = sha(b"".join(len(part).to_bytes(8, "big") + part for part in parts))
        raw = (node["prefix"] + digest).encode()
    if original:
        assert len(raw) == node["bytes"] and sha(raw) == node["sha256"], (kind, key)
    if len(raw) <= 65536:
        memo[key] = raw
    return raw


def normalized_proof(corpus):
    nodes = corpus["nodes"]
    memo = {}
    for key in nodes:
        evaluate(nodes, key, corpus["original_root"], original=True, memo=memo)
    rows, normalized = [], {}
    for row in corpus["cases"]:
        record = {key: value for key, value in row.items() if key not in ("tree", "workspace", "cwd", "argv", "cli_expected", "sdk_expected", "python_report", "python_report_utf8", "guard_control_ascii", "guard_unselected_ascii", "python_stdout", "python_stderr", "python_error", "checkpoint_diagnostic", "sdk")}
        record["tree"] = []
        for node in row["tree"]:
            entry = {key: value for key, value in node.items() if key not in ("device", "inode", "mtime_ns", "data", "target")}
            for slot in ("data", "target"):
                if slot in node:
                    entry[slot] = sha(evaluate(nodes, node[slot], "/historical-authority-root", normalized=True, memo=normalized))
            record["tree"].append(entry)
        for slot in ("workspace", "cwd", "cli_expected", "sdk_expected", "python_report", "python_report_utf8", "guard_control_ascii", "guard_unselected_ascii", "python_stdout", "python_stderr", "python_error", "checkpoint_diagnostic"):
            if row.get(slot) is not None:
                record[slot] = sha(evaluate(nodes, row[slot], "/historical-authority-root", normalized=True, memo=normalized))
        record["argv"] = [sha(evaluate(nodes, key, "/historical-authority-root", normalized=True, memo=normalized)) for key in row["argv"]]
        if row.get("sdk") is not None:
            record["sdk"] = {key: sha(evaluate(nodes, value, "/historical-authority-root", normalized=True, memo=normalized)) if key != "revision" else value for key, value in row["sdk"].items()}
        rows.append(sha(encoded(record)))
    return rows


def verify_action_rebinding(module, corpus):
    """Historical SDK verification of every rebound oracle input, no candidate.

    This catches missing hash-preimage or stat bindings before retiring the live
    parent. All expected data still comes from the original historical check.
    """
    count = 0
    for row in corpus["cases"]:
        if row["category"] == "cli_refusals":
            continue
        with tempfile.TemporaryDirectory(prefix="action-binding-proof-") as temporary:
            root = Path(temporary)
            memo = {}
            for entry in row["tree"]:
                if entry["kind"] == "directory":
                    path = root / os.fsdecode(base64.b64decode(entry["path"]))
                    path.mkdir(exist_ok=True)
                    path.chmod(entry["mode"])
            for entry in row["tree"]:
                path = root / os.fsdecode(base64.b64decode(entry["path"]))
                if entry["kind"] == "file":
                    path.write_bytes(evaluate(corpus["nodes"], entry["data"], root, memo=memo))
                    path.chmod(entry["mode"])
                elif entry["kind"] == "symlink":
                    path.symlink_to(os.fsdecode(evaluate(corpus["nodes"], entry["target"], root, memo=memo)))
                elif entry["kind"] == "fifo":
                    os.mkfifo(path, entry["mode"])
            workspace = Path(os.fsdecode(evaluate(corpus["nodes"], row["workspace"], root, memo=memo)))
            try:
                report = module.actions.ActionStore(workspace).inspect(row["action_id"])
            except module.storage.StorageError as error:
                assert row["python_fatal"] is not None and re.search(row["python_fatal"], str(error)), (row["id"], error)
            else:
                assert row["python_fatal"] is None, row["id"]
                try:
                    with contextlib.redirect_stderr(io.StringIO()):
                        report["checkpoint"] = module.coven.checkpoint_view(workspace, report["checkpoint_id"]).to_dict()
                except (module.storage.StorageError, SystemExit) as error:
                    report["checkpoint_error"] = str(error)
                report["outcome"] = "inspected"
                actual = json.dumps(report, ensure_ascii=True, separators=(",", ":")).encode()
                expected = evaluate(corpus["nodes"], row["python_report"], root, memo=memo)
                assert actual == expected, (row["id"], sha(actual), sha(expected))
            count += 1
    assert count == 127
    return count


def verify(project, root):
    root = root.resolve(strict=True)
    assert root != project and not root.is_relative_to(project) and not project.is_relative_to(root)
    assert not (root / ".git").exists() and not list(root.rglob("*.pyc"))
    paths = subprocess.check_output(["git", "ls-tree", "-r", "--name-only", PIN, "runner", "tests", "src"], cwd=project).decode().splitlines()
    paths = [path for path in paths if "__pycache__" not in path and not path.endswith(".pyc") and (path.endswith((".py", ".rs")))]
    pins = {}
    for path in paths:
        raw = subprocess.check_output(["git", "show", f"{PIN}:{path}"], cwd=project)
        assert (root / path).read_bytes() == raw, path
        pins[path] = sha(raw)
    assert sum(path.startswith("runner/") for path in pins) == 25
    assert all(path in pins for path in HARNESSES.values())
    return pins


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--historical-root", type=Path)
    parser.add_argument("--export-pin", choices=[PIN])
    parser.add_argument("--check", action="store_true")
    parser.add_argument("--capture-child", nargs=2, help=argparse.SUPPRESS)
    args = parser.parse_args()
    assert sys.version_info[:3] == (3, 14, 8) and sys.flags.isolated and sys.dont_write_bytecode
    if args.capture_child:
        capture(Path(args.capture_child[0]), args.capture_child[1])
        return
    project = Path(__file__).resolve().parents[1]
    destination = project / "tests/retirement/fixtures"
    if args.check:
        for kind in HARNESSES:
            raw = (destination / f"integration_authority_{kind}.json").read_bytes()
            provenance = json.loads((destination / f"integration_authority_{kind}_provenance.json").read_bytes())
            corpus = json.loads(raw)
            assert sha(raw) == provenance["corpus_sha256"]
            assert sha(Path(__file__).read_bytes()) == provenance["capture_tool_sha256"]
            assert normalized_proof(corpus) == provenance["normalized_rows"]
            assert [row["id"] for row in corpus["cases"]] == provenance["case_ids"]
            for path, digest in provenance["source_sha256"].items():
                assert sha(subprocess.check_output(["git", "show", f"{PIN}:{path}"], cwd=project)) == digest
            print(f"{kind}: {len(corpus['cases'])} exact rows, complete byte expressions and repeat/source proof verified; {corpus['counts']}")
        return
    if args.historical_root is None:
        parser.error("--historical-root is required for capture")
    cache = Path.home() / ".cache/agent-test-runs"
    assert cache.is_dir() and not cache.resolve().is_relative_to("/tmp") and not cache.resolve().is_relative_to("/dev/shm")
    assert shutil.disk_usage(cache).free > 1024**3
    def interrupted(signum, _frame):
        raise KeyboardInterrupt(f"signal {signum}")
    signal.signal(signal.SIGINT, interrupted)
    signal.signal(signal.SIGTERM, interrupted)
    exported = False
    try:
        if args.export_pin:
            assert args.historical_root.parent.resolve() == cache.resolve()
            assert args.historical_root.name.startswith("integration-authority-action-ledger.") and not args.historical_root.exists()
            args.historical_root.mkdir()
            exported = True
            raw = subprocess.check_output(["git", "archive", PIN], cwd=project)
            with tarfile.open(fileobj=io.BytesIO(raw)) as tar:
                for member in tar:
                    if "__pycache__" not in Path(member.name).parts and not member.name.endswith(".pyc"):
                        tar.extract(member, args.historical_root, filter="data")
        pins = verify(project, args.historical_root)
        with tempfile.TemporaryDirectory(prefix="integration-authority-action-ledger-run-", dir=cache) as temporary:
            run = Path(temporary)
            for kind in HARNESSES:
                results = []
                for repeat in range(2):
                    scratch = run / f"{kind}-{repeat}"
                    scratch.mkdir()
                    env = dict(PATH="/usr/bin", HOME=str(scratch), LANG="C.UTF-8", LC_ALL="C.UTF-8", TMPDIR=str(scratch), COVEN_MULTIPLEXER="")
                    stdout, stderr = scratch / "capture.stdout", scratch / "capture.stderr"
                    with stdout.open("wb") as out, stderr.open("wb") as err:
                        child = subprocess.Popen([sys.executable, "-I", "-B", str(Path(__file__).resolve()), "--capture-child", str(args.historical_root.resolve()), kind], cwd=args.historical_root, env=env, stdout=out, stderr=err, start_new_session=True)
                        try:
                            assert child.wait(timeout=240) == 0, stderr.read_text()
                        finally:
                            if child.poll() is None:
                                os.killpg(child.pid, signal.SIGKILL)
                            child.wait()
                    results.append(json.loads(stdout.read_bytes()))
                proof = normalized_proof(results[0])
                other = normalized_proof(results[1])
                assert proof == other, (kind, [(results[0]["cases"][i]["id"], a, b) for i, (a, b) in enumerate(zip(proof, other)) if a != b])
                corpus = results[0]
                raw = encoded(corpus)
                provenance = dict(schema_version=1, historical_commit=PIN, corpus_sha256=sha(raw), source_sha256=pins,
                                  capture_tool_sha256=sha(Path(__file__).read_bytes()),
                                  interpreter=dict(version=sys.version, sha256=sha(Path(sys.executable).read_bytes()), isolated=True, bytecode=False),
                                  case_ids=[row["id"] for row in corpus["cases"]], counts=corpus["counts"], normalized_rows=proof,
                                  repeated_captures=2, expected_metadata_rebound_equal=True,
                                  metadata_patches=["uuid.uuid4 (valid version-4 deterministic sequence)", f"coven.now -> {STAMP}"],
                                  expected_bindings="captured root prefix and exact JSON location device/inode scalar slots only; inode/device +2**64 mutations retained; expected hashes recomputed over captured preimages, never candidate output",
                                  capture_boundary="original action oracle-only control flow plus five explicit original CLI policies; original ledger Python comparisons plus recorded native-only policies; no candidate executed",
                                  platform_gates="Unix; original unavailable-artifact rows apply only when geteuid != 0",
                                  original_assertion_lines=corpus["original_assertion_lines"],
                                  parent_gate="pending; no Cargo compilation or native test execution by worker")
                (destination / f"integration_authority_{kind}.json").write_bytes(raw)
                (destination / f"integration_authority_{kind}_provenance.json").write_bytes(encoded(provenance))
                print(f"{kind}: {len(corpus['cases'])} complete cases; {corpus['counts']}; repeat expected-metadata equivalence proved")
    finally:
        if exported:
            shutil.rmtree(args.historical_root)
    print("owned capture artifacts cleaned after all children reaped")


if __name__ == "__main__":
    main()
