#!/usr/bin/env python3
"""Optional historical runtime capture. Requires an explicit pinned Git export.

This tool is never invoked by the native integration test. No native outputs are
used as references. The only executables compiled here are inert test fixtures.
"""
import argparse
import base64
import hashlib
import importlib.util
import json
import os
import re
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import tempfile
from datetime import datetime, timedelta, timezone
import uuid

PIN = "a6ab8bfa27a069e21bb6126c1a40f453b5dae252"
NAMES = [name for backend in ("tmux", "herdr") for name in
         ("fresh-" + backend, "legacy-" + backend, "legacy-caller-path-" + backend,
          "frozen-path-" + backend)] + ["raw-tampered-inputs", "failure-query",
         "failure-present", "failure-partial", "unknown-acknowledgement",
         "conditional-submit-race", "activation-drains-admitted-legacy",
         "invalid-arguments-no-effects"]
CHILDREN = []


def sha(raw):
    return hashlib.sha256(raw).hexdigest()


def encode(value):
    return (json.dumps(value, ensure_ascii=True, sort_keys=True, indent=2) + "\n").encode()


def equivalence(corpus, full=False):
    """Compare full reconstructible calls, binding only named metadata slots."""
    calls = corpus["calls"]
    suite = str(Path(calls[0]["root"]).parent)
    bindings = {suite: "<OWNED-SUITE>"}
    roots = list(dict.fromkeys(call["root"] for call in calls))
    for call in calls:
        for key, value in (("device", 1), ("inode", roots.index(call["root"]) + 1)):
            for separator in (":", ": "):
                before = f'"{key}"{separator}{call["location"][key]}'
                after = f'"{key}"{separator}{value}'
                bindings[before] = after
                bindings[before.replace('"', '\\"')] = after.replace('"', '\\"')
    blobs = {key: base64.b64decode(value) for key, value in corpus["blobs"].items()}

    def substitution(mapping):
        pairs = {key.encode(): value.encode() for key, value in mapping.items() if key != value}
        pattern = re.compile(b"|".join(re.escape(key) for key in sorted(pairs, key=len, reverse=True)))

        def apply(raw):
            try:
                raw.decode("utf-8")
            except UnicodeError:
                return raw
            return pattern.sub(lambda match: pairs[match[0]], raw)
        return apply

    for _ in range(32):
        apply = substitution(bindings)
        updated = dict(bindings)
        for token, recipe in corpus["recipes"].items():
            raw = apply(blobs[recipe["blob"]])
            if recipe["kind"] == "base64":
                value = base64.b64encode(raw).decode()
            elif recipe["kind"] == "framed":
                parts = (recipe["domain"].encode(), apply(recipe["name"].encode()), raw)
                framed = b"".join(len(part).to_bytes(8, "big") + part for part in parts)
                value = recipe["domain"] + ":" + sha(framed)
            else:
                value = recipe["domain"] + sha(raw)
            updated[token] = value
        if updated == bindings:
            break
        bindings = updated
    else:
        raise AssertionError("expected-byte dependency graph did not converge")
    apply = substitution(bindings)

    def tree(values):
        result = {}
        for name, key in values.items():
            raw = apply(blobs[key])
            if name == "runtime-fixture-calls.jsonl":
                rows = [json.loads(line) for line in raw.splitlines()]
                for row in rows:
                    assert type(row["at_ns"]) is int and row["at_ns"] > 0
                    row["at_ns"] = 0
                raw = encode(rows)
            result[apply(name.encode()).decode()] = base64.b64encode(raw).decode()
        return result

    result = []
    for call in calls:
        item = {key: value for key, value in call.items()
                if key not in ("input", "output", "home_input", "home_output", "stdout", "stderr", "stdin", "native_stdout", "location")}
        item = json.loads(apply(encode(item)))
        for key in ("input", "output", "home_input", "home_output"):
            item[key] = tree(call[key])
        for key in ("stdout", "stderr", "stdin", "native_stdout"):
            item[key] = None if call.get(key) is None else base64.b64encode(apply(blobs[call[key]])).decode()
        result.append(item)
    return result if full else sha(encode(result))


def validate(corpus):
    assert corpus["schema_version"] == 1 and corpus["historical_commit"] == PIN
    assert not corpus["historical_failures"]
    assert [row["name"] for row in corpus["scenarios"]] == NAMES
    assert [index for row in corpus["scenarios"] for index in row["calls"]] == list(range(len(corpus["calls"])))
    for key, value in corpus["blobs"].items():
        assert sha(base64.b64decode(value, validate=True)) == key
    for index, row in enumerate(corpus["calls"]):
        assert row["id"] == index and row["scenario"] in NAMES
        assert row["id"] in next(s for s in corpus["scenarios"] if s["name"] == row["scenario"])["calls"]
        for name in ("input", "output", "home_input", "home_output"):
            assert all(not Path(path).is_absolute() and ".." not in Path(path).parts for path in row[name])
            assert all(key in corpus["blobs"] for key in row[name].values())
        assert all(row[name] in corpus["blobs"] for name in ("stdout", "stderr"))
    assert corpus["inherited_fd_cli_calls"] == len(corpus["calls"])
    assert corpus["fd_probe_self_checks"] == 1
    assert len(corpus["calls"]) == 176
    assert [len(row["calls"]) for row in corpus["scenarios"]] == [16,15,6,10,16,17,6,10,9,10,10,12,14,11,5,9]
    assert sum(corpus["routes"].values()) == 176
    for token, recipe in corpus["recipes"].items():
        raw = base64.b64decode(corpus["blobs"][recipe["blob"]])
        if recipe["kind"] == "base64":
            expected = base64.b64encode(raw).decode()
        elif recipe["kind"] == "framed":
            parts = recipe["domain"].encode(), recipe["name"].encode(), raw
            expected = recipe["domain"] + ":" + sha(b"".join(len(p).to_bytes(8,"big")+p for p in parts))
        else:
            assert recipe["kind"] in ("rawsha", "canonical")
            if recipe["kind"] == "canonical":
                assert json.dumps(json.loads(raw), ensure_ascii=False, sort_keys=True, separators=(",", ":")).encode() == raw
            expected = recipe["domain"] + sha(raw)
        assert token == expected


def capture(archive, run, backend):
    sys.path.insert(0, str(archive))
    spec = importlib.util.spec_from_file_location("historical_runtime", archive / "tests/_runtime_launch_parity.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    original_equal = module.equal

    def historical_equal(actual, expected, label):
        if label == "actual transport transcript parity":
            # Python's interactive review historically inherits its input pipe;
            # the native executor deliberately supplies /dev/null. Preserve the
            # historical observation in the corpus, but don't abort the rest of
            # the original scenario on this native-only assertion.
            actual = [{k: v for k, v in row.items() if k != "stdin_null"} for row in actual]
            expected = [{k: v for k, v in row.items() if k != "stdin_null"} for row in expected]
        return original_equal(actual, expected, label)

    module.equal = historical_equal
    original_contract = module.Workspace.transport_contract

    def historical_contract(workspace, records, frozen=True, null=True):
        return original_contract(workspace, records, frozen=frozen, null=False)

    module.Workspace.transport_contract = historical_contract
    blobs, rows, scenarios, recipes = {}, [], [], {}

    def blob(raw):
        key = sha(raw)
        blobs[key] = base64.b64encode(raw).decode()
        return key

    def tree(root):
        result = {}
        for path in sorted(root.rglob("*")):
            if not path.is_file():
                continue
            raw = path.read_bytes()
            result[str(path.relative_to(root))] = blob(raw)
            if path.parent.name == "checkpoints" and path.suffix == ".md":
                try:
                    view, _, _, excluded = module.checkpoints._parse(path.stem, raw)
                except module.checkpoints.CheckpointError:
                    continue
                remaining, cursor = [], 0
                for start, end in sorted(excluded):
                    remaining.append(raw[cursor:max(cursor, start)])
                    cursor = max(cursor, end)
                remaining.append(raw[cursor:])
                for kind, data, token in (("snapshot", raw, view.revision),
                                           ("scope", b"".join(remaining), view.scope_revision)):
                    recipes[token] = dict(kind="framed", name=path.stem,
                                          domain="checkpoint-" + kind + "-v1", blob=blob(data))
            if path.name == "runtime-launch-control.json" or path.parent.name == "actions":
                try:
                    value = json.loads(raw)
                except ValueError:
                    continue
                domain = "runtime-launch-control-v1:" if path.name == "runtime-launch-control.json" else "runtime-launch-manifest-v1:"
                canonical = module.canonical(value)
                recipes[domain + sha(canonical)] = dict(kind="canonical", blob=blob(canonical), domain=domain)
                if isinstance(value, dict) and "inputs" in value:
                    for item in value["inputs"]["files"]:
                        if item["bytes"] is not None:
                            data = base64.b64decode(item["bytes"])
                            recipes[item["bytes"]] = dict(kind="base64", blob=blob(data), domain="")
                            recipes[item["sha256"]] = dict(kind="rawsha", blob=blob(data), domain="")
        return result

    bootstrap = "\n".join([
        "import sys,os,uuid,hashlib,itertools",
        "from pathlib import Path",
        "from datetime import datetime,timedelta,timezone",
        "sys.path.insert(0," + repr(str(archive)) + ")",
        "from runner import coven",
        "seed=int((Path(os.environ['HOME'])/'.runtime-capture-seed').read_text())",
        "ids=itertools.count();clocks=itertools.count()",
        "uuid.uuid4=lambda:uuid.UUID(bytes=hashlib.sha256(f'{seed}:{next(ids)}'.encode()).digest()[:16],version=4)",
        "coven.now=lambda:(datetime(2000,1,1,tzinfo=timezone.utc)+timedelta(seconds=seed,microseconds=next(clocks))).isoformat()",
        "raise SystemExit(coven.main(sys.argv[1:]))",
    ])
    forwarder = run / "historical-cli.rs"
    forwarder.write_text("use std::os::unix::process::CommandExt;fn main(){let e=std::process::Command::new(" + json.dumps(sys.executable) +
                         ").args([\"-I\",\"-B\",\"-c\"," + json.dumps(bootstrap) +
                         "]).args(std::env::args_os().skip(1)).exec();panic!(\"{e}\");}")
    binary = run / "historical-cli"
    subprocess.run(["rustc", "--edition=2024", str(forwarder), "-o", str(binary)], check=True)
    suite = module.Suite(run / "suite", str(binary), str(backend))
    original_start, original_case = module.Workspace.start, suite.case
    original_popen = subprocess.Popen

    def popen(*args, **kwargs):
        kwargs["start_new_session"] = True
        child = original_popen(*args, **kwargs)
        CHILDREN.append(child)
        return child

    subprocess.Popen = popen
    original_run = module.Workspace.run

    def historical_run(workspace, *args, **kwargs):
        result = original_run(workspace, *args, **kwargs)
        if current == "raw-tampered-inputs" and isinstance(result, tuple):
            out, err = result
            if err == b"[ERROR] captured inputs changed\n":
                # Original assertion spells the native error code. Raw Python
                # stderr is already recorded by Child.communicate above.
                return out, b"action_captured_inputs_changed\n"
        return result

    module.Workspace.run = historical_run
    current = None

    class Child:
        def __init__(self, child, row, workspace):
            self.child, self.row, self.workspace = child, row, workspace
            self.finished = False

        def __getattr__(self, key):
            return getattr(self.child, key)

        def communicate(self, *args, **kwargs):
            out, err = self.child.communicate(*args, **kwargs)
            if not self.finished:
                self.row.update(code=self.child.returncode, stdout=blob(out), stderr=blob(err),
                                output=tree(self.workspace.root), home_output=tree(self.workspace.home))
                if self.child.returncode == 0 and self.row["args"][0] in ("approve", "suggest"):
                    receipt = json.loads(out)
                    projected = dict(receipt)
                    warnings = []
                    for warning in receipt["warnings"]:
                        prefix = "Checkpoint committed; notice delivery/history failed for clippy: "
                        assert warning.startswith(prefix)
                        detail = warning.removeprefix(prefix)
                        if detail == "Approved runtime-launch mode is enabled; use action prepare-runtime-launch/inspect/submit. Legacy launch, restart, pane delivery, and agent stop are disabled; use action stop for scoped operator control":
                            code = "legacy_runtime_disabled"
                        else:
                            assert detail == "Agent pane delivery failed for clippy: injected required command failure", detail
                            code = "agent_pane_delivery_failed"
                        warnings.append(prefix + code)
                    projected["warnings"] = warnings
                    self.row["native_stdout"] = blob(json.dumps(projected, ensure_ascii=False).encode() + b"\n")
                    self.row["native_profile"] = "pinned native notifier/runtime error codes; all other historical receipt fields unchanged"
                self.finished = True
            return out, err

    def start(workspace, *args, input=None):
        ordinal = len(rows)
        (workspace.home / ".runtime-capture-seed").write_text(str(ordinal))
        counters = dict(ids=0, clocks=0)

        def identity():
            counters["ids"] += 1
            return uuid.UUID(bytes=hashlib.sha256(f"parent:{ordinal}:{counters['ids']}".encode()).digest()[:16], version=4)

        def clock():
            counters["clocks"] += 1
            return (datetime(2001, 1, 1, tzinfo=timezone.utc) + timedelta(seconds=ordinal, microseconds=counters["clocks"])).isoformat()

        module.uuid.uuid4 = identity
        module.coven.now = clock
        row = dict(id=len(rows), scenario=current, args=list(args),
                   root=str(workspace.root), home=str(workspace.home), caller=str(workspace.caller),
                   env=dict(workspace.env), stdin=None if input is None else blob(input),
                   input=tree(workspace.root), home_input=tree(workspace.home),
                   location=dict(device=workspace.root.stat().st_dev, inode=workspace.root.stat().st_ino))
        rows.append(row)
        return Child(original_start(workspace, *args, input=input), row, workspace)

    def case(name, function):
        nonlocal current
        current = name
        start = len(rows)
        original_case(name, function)
        if name == "activation-drains-admitted-legacy":
            # The original joins delivery before activation. Snapshotting in
            # between those joins would freeze a scheduler-dependent publication
            # race. Both complete streams are retained; effects for these two
            # overlapping calls have the explicit all-contenders-reaped boundary.
            for row in rows[start:]:
                if row["args"][:2] == ["action", "enable-runtime-launch"] or "admitted-before-activation" in row["args"]:
                    row.update(output=tree(Path(row["root"])), home_output=tree(Path(row["home"])),
                               effect_boundary="all-contenders-reaped")
        scenarios.append(dict(name=name, calls=list(range(start, len(rows)))))

    module.Workspace.start, suite.case = start, case
    for backend_name in ("tmux", "herdr"):
        suite.case("fresh-" + backend_name, lambda b=backend_name: module.success(suite, b))
        suite.case("legacy-" + backend_name, lambda b=backend_name: module.legacy(suite, b))
        suite.case("legacy-caller-path-" + backend_name, lambda b=backend_name: module.path_resolution(suite, b, False))
        suite.case("frozen-path-" + backend_name, lambda b=backend_name: module.path_resolution(suite, b, True))
    suite.case("raw-tampered-inputs", lambda: module.tampered(suite))
    for kind in ("query", "present", "partial"):
        suite.case("failure-" + kind, lambda k=kind: module.failed_transport(suite, k))
    suite.case("unknown-acknowledgement", lambda: module.unknown(suite))
    suite.case("conditional-submit-race", lambda: module.conditional_race(suite))
    suite.case("activation-drains-admitted-legacy", lambda: module.activation_drains(suite))
    suite.case("invalid-arguments-no-effects", lambda: module.invalid_arguments(suite))
    assert [row["name"] for row in scenarios] == NAMES
    subprocess.Popen = original_popen
    assert not suite.failures, suite.failures
    return dict(schema_version=1, historical_commit=PIN, scenarios=scenarios, calls=rows,
                blobs=blobs, recipes=recipes, historical_failures=suite.failures, routes=dict(suite.routes),
                inherited_fd_cli_calls=suite.inherited_fd_cli_calls, fd_probe_self_checks=1)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--historical-root", required=True, type=Path)
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args()
    assert sys.version_info[:3] == (3, 14, 8) and sys.flags.isolated and sys.dont_write_bytecode
    project = Path(__file__).resolve().parents[1]
    archive = args.historical_root.resolve(strict=True)
    assert not archive.is_relative_to(project)
    paths = subprocess.check_output(["git", "ls-tree", "-r", "--name-only", PIN,
                                     "runner", "tests", "src", "examples"], cwd=project).decode().splitlines()
    pins = {}
    for path in paths:
        if path.endswith(".py") or path.startswith(("src/", "examples/", "tests/fixtures/")) or path in ("tests/runtime_launch_workflow.rs", "tests/support/runtime_backend_fixture.rs"):
            raw = subprocess.check_output(["git", "show", f"{PIN}:{path}"], cwd=project)
            assert (archive / path).read_bytes() == raw, path
            pins[path] = sha(raw)
    assert sum(path.startswith("runner/") for path in pins) == 25
    assert not list(archive.rglob("*.pyc"))
    if args.check:
        raw = args.output.read_bytes()
        provenance = json.loads(args.output.with_name(args.output.stem + "_provenance.json").read_bytes())
        corpus = json.loads(raw)
        validate(corpus)
        assert provenance["corpus_sha256"] == sha(raw)
        assert provenance["capture_tool_sha256"] == sha(Path(__file__).read_bytes())
        assert provenance["source_sha256"] == pins
        assert provenance["repeat_equivalence_sha256"] == equivalence(corpus)
        print("176 original calls, 16 named scenarios, full bytes/effects, expected-byte recipes and repeat/source proofs verified")
        return
    cache = Path.home() / ".cache/agent-test-runs"
    assert cache.is_dir() and shutil.disk_usage(cache).free > 1024 ** 3
    assert not any(cache.resolve().is_relative_to(path) for path in ("/tmp", "/dev/shm"))
    assert subprocess.check_output(["stat", "-f", "-c", "%T", str(cache)]).strip() not in (b"tmpfs", b"ramfs")
    assert args.output.parent.is_dir()
    signal.signal(signal.SIGTERM, lambda *_: (_ for _ in ()).throw(KeyboardInterrupt()))
    with tempfile.TemporaryDirectory(prefix="integration-runtime-capture-", dir=cache) as temporary:
        run = Path(temporary)
        os.environ["TMPDIR"] = temporary
        tempfile.tempdir = temporary
        fixture = run / "backend"
        subprocess.run(["rustc", "--edition=2024", "-O", str(archive / "tests/support/runtime_backend_fixture.rs"),
                        "-o", str(fixture)], check=True)
        (run / "first").mkdir()
        (run / "first/suite").mkdir()
        (run / "second").mkdir()
        (run / "second/suite").mkdir()
        try:
            corpus = capture(archive, run / "first", fixture)
            repeat = capture(archive, run / "second", fixture)
            validate(corpus)
            validate(repeat)
            fingerprint = equivalence(corpus)
            if fingerprint != equivalence(repeat):
                first, second = equivalence(corpus, True), equivalence(repeat, True)
                for left, right in zip(first, second):
                    if left != right:
                        for key in left:
                            if left[key] != right[key]:
                                if isinstance(left[key], dict):
                                    for name in left[key].keys() | right[key].keys():
                                        if left[key].get(name) != right[key].get(name):
                                            a, b = left[key].get(name), right[key].get(name)
                                            if a and b:
                                                a, b = base64.b64decode(a), base64.b64decode(b)
                                            raise AssertionError((left["id"], key, name, a, b))
                                raise AssertionError((left["id"], key, left[key], right[key]))
                raise AssertionError("repeated capture cardinality differs")
        finally:
            for child in reversed(CHILDREN):
                if child.poll() is None:
                    os.killpg(child.pid, signal.SIGKILL)
                child.wait()
        raw = encode(corpus)
        args.output.write_bytes(raw)
        args.output.with_name(args.output.stem + "_provenance.json").write_bytes(encode(dict(
            historical_commit=PIN, corpus_sha256=sha(raw), source_sha256=pins,
            repeat_equivalence_sha256=fingerprint,
            interpreter=dict(version=sys.version, executable_sha256=sha(Path(sys.executable).read_bytes()), isolated=True, bytecode=False),
            capture_tool_sha256=sha(Path(__file__).read_bytes()),
            metadata_bindings=["workspace/caller/HOME/bin paths", "workspace device/inode", "UUIDv4 production sites", "UTC event/decision clocks", "backend at_ns"],
            metadata_patch_targets=["uuid.uuid4 in isolated historical CLI", "runner.coven.now in isolated historical CLI", "uuid.uuid4 and runner.coven.now in historical harness parent"],
            concurrent_effect_boundary="activation delivery/enable effects sampled only after both contenders reaped; complete individual streams retained; native driver exercises live barriers rather than replaying frozen race outcomes",
            native_profiles={"interactive_review_stdin": "Python inherits input pipe; native requires /dev/null", "raw_input_refusal": "Python '[ERROR] captured inputs changed'; native action_captured_inputs_changed", "invalid_arguments": "retain full historical argparse stderr; original native guard requires nonzero status/nonempty stderr and zero effects"},
            interoperability="Historical Python qualification retained; current native independent process contenders required.",
            scenario_manifest=corpus["scenarios"])))
        print(json.dumps(dict(calls=len(corpus["calls"]), scenarios=len(corpus["scenarios"]),
                              historical_failures=corpus["historical_failures"])))


if __name__ == "__main__":
    main()
