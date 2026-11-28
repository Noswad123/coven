#!/usr/bin/env python3
"""Capture complete activation/confirmation SDK corpora from an explicit Git pin.

Optional evidence generation only. No native executable, provider or race is run.
The original nested emit/oracle functions execute unchanged; their calls and
print emissions are observed to retain every request and its complete FS effects.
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

PIN = "a6ab8bfa27a069e21bb6126c1a40f453b5dae252"
HARNESSES = {"activation": "tests/_baseline_activation.py",
             "confirmation": "tests/_authority_confirmation.py"}
COUNTS = {
    "activation": {"abort:ok": 20, "abort:refusal": 7, "import:ok": 14,
                   "import:prepared": 4, "import:profile": 4, "import:refusal": 18,
                   "resume:ok": 17, "resume:prepared": 4, "resume:refusal": 45},
    "confirmation": {"Confirmed": 24, "ActiveConfirmedClear": 30, "DisabledObserved": 2,
                     "prepared_attempt_blocks_mutation": 6, "invalid": 31,
                     "native_profile": 1, "absent": 1},
}


def sha(raw):
    return hashlib.sha256(raw).hexdigest()


def encoded(value):
    return (json.dumps(value, ensure_ascii=True, sort_keys=True, indent=2,
                       allow_nan=False) + "\n").encode()


def envelope(value):
    raw = encoded(value)
    return dict(json=raw.decode(), sha256=sha(raw))


class Evidence:
    def __init__(self):
        self.chunks, self.blobs, self.trees = {}, {}, {}

    def blob(self, raw):
        digest = sha(raw)
        if digest not in self.blobs:
            chunks = []
            for start in range(0, len(raw), 4096):
                chunk = raw[start:start + 4096]
                key = sha(chunk)
                self.chunks[key] = base64.b64encode(chunk).decode()
                chunks.append(key)
            self.blobs[digest] = dict(length=len(raw), chunks=chunks)
        return digest

    def tree(self, root):
        entries = []

        def visit(path):
            metadata = path.lstat()
            entry = dict(path=path.relative_to(root).as_posix(),
                         mode=stat.S_IMODE(metadata.st_mode), mtime_ns=metadata.st_mtime_ns)
            if stat.S_ISDIR(metadata.st_mode):
                entry["kind"] = "directory"
            elif stat.S_ISREG(metadata.st_mode):
                entry.update(kind="file", blob=self.blob(path.read_bytes()))
            elif stat.S_ISLNK(metadata.st_mode):
                entry.update(kind="symlink", target=os.readlink(path))
            elif stat.S_ISFIFO(metadata.st_mode):
                entry["kind"] = "fifo"
            else:
                raise AssertionError((path, metadata.st_mode))
            entries.append(entry)
            if entry["kind"] == "directory":
                for child in sorted(path.iterdir()):
                    visit(child)

        visit(root)
        item = envelope(entries)
        self.trees[item["sha256"]] = item["json"]
        return item["sha256"]


def capture(archive, root, kind):
    sys.path[:0] = [str(archive), str(archive / "tests")]
    spec = importlib.util.spec_from_file_location("historical_sdk", archive / HARNESSES[kind])
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    evidence = Evidence()
    rows, emissions, summary = [], [], None
    original_oracle = module.oracle
    observed = None

    def view(path):
        try:
            selected = module.ledger.LedgerStore(path).read()
        except (module.storage.StorageError, OSError, ValueError):
            return None
        if selected is None:
            return None
        return dict(revision=selected.revision,
                    tasks=evidence.blob(module.ledger._canonical(selected.tasks)),
                    projection=evidence.blob(selected.projection_bytes),
                    workspace_id=selected.workspace_id, epoch_id=selected.epoch_id)

    def oracle(path, *args, **kwargs):
        nonlocal observed
        # Setup assertions also call oracle. Only an original emit invocation is
        # a corpus row; never inflate cardinality with incidental setup calls.
        caller = sys._getframe(1)
        if caller.f_code.co_name != "emit":
            return original_oracle(path, *args, **kwargs)
        before = evidence.tree(path)
        result = original_oracle(path, *args, **kwargs)
        observed = dict(input_oracle=before, output=evidence.tree(path),
                        python_result=result, view=view(path))
        if kind == "activation" and result == "ok" and args[0] != "abort":
            previous_print = module.print
            module.print = print
            try:
                with contextlib.redirect_stdout(io.StringIO()):
                    module.verify(path, canonical=args[0] == "import")
            finally:
                module.print = previous_print
            observed["python_readback_verified"] = True
            selected = module.ledger.LedgerStore(path).read()
            frame = path / module.ledger.LEDGER / selected.epoch_id / "frames/00000000000000000000.frame"
            observed["baseline_payload"] = evidence.blob(module.ledger._canonical(module.ledger._payload(frame.read_bytes())))
        if kind == "activation" and caller.f_locals["roundtrip"]:
            # Historical readback/resume/follow-up evidence, not a frozen race or
            # a claim that a live legacy writer currently runs in native tests.
            before_revision = module.ledger.LedgerStore(path).read().revision
            (path / module.ledger.MARKER).unlink()
            with module.lock(path) as held:
                selected = module.ledger.LedgerStore(path).resume_import(module.token(path), held)
                assert selected.revision == before_revision
                module.ledger.LedgerStore(path).publish_projection(selected, held)
            module.append(path)
            module.append(path, "assign")
            observed["roundtrip"] = dict(input=evidence.tree(path), view=view(path),
                                         resumed_revision=before_revision)
        return result

    module.oracle = oracle

    def emitted(*items, **kwargs):
        nonlocal summary
        assert len(items) == 1 and isinstance(items[0], str), items
        item = json.loads(items[0])
        emissions.append(items[0] + "\n")
        if item["kind"] == "summary":
            assert summary is None
            summary = item
            return
        assert item["kind"] == "case" and summary is None
        ordinal = len(rows) + 1
        assert Path(item["path"]).name == f"case-{ordinal:03d}"
        # Capture the actual emitted fixture, not the differently rooted oracle
        # clone, including exact symlink text, marker, frames and raw backup.
        row = dict(id=f"{kind}-{ordinal:03d}", original_json=items[0],
                   request={key: value for key, value in item.items() if key != "path"},
                   input=evidence.tree(Path(item["path"])), **observed)
        if kind == "confirmation":
            # Oracle's only writes are the explicit action window. The selected
            # guard operation is read/fsync-only; output is the native input
            # after that window while its previously retained View stays old.
            row["action_output"] = row["output"]
        rows.append(dict(id=row["id"], **envelope(row)))

    module.print = emitted
    module.main(root)
    assert len(rows) == summary["total"] == sum(COUNTS[kind].values())
    assert summary["counts"] == COUNTS[kind]
    locks = []
    for name, source in summary["locks"].items():
        path = root / "lock-oracle"
        module.copytree(Path(source), path)
        try:
            initial = evidence.tree(path)
            action = {"clear": "prepare", "prepared": "cancel", "resume": "prepare"}[name] if kind == "activation" else name
            module.action(path, action)
            after = evidence.tree(path)
            reverse = None
            if kind == "activation" and name != "prepared":
                module.action(path, "cancel")
                reverse = evidence.tree(path)
            locks.append(dict(id=f"{kind}-lock-{name}", name=name, action=action,
                              input=initial, output=after, reverse=reverse))
        finally:
            shutil.rmtree(path)
    stdout = "".join(emissions).encode()
    result = dict(schema_version=1, historical_commit=PIN, kind=kind,
                  cases=rows, counts=summary["counts"], total=len(rows), locks=locks,
                  original_stdout=evidence.blob(stdout), trees=evidence.trees,
                  blobs=evidence.blobs, chunks=evidence.chunks)
    print(json.dumps(result, ensure_ascii=True, sort_keys=True))


def validate(corpus, provenance, project):
    kind = corpus["kind"]
    count = sum(COUNTS[kind].values())
    assert corpus["total"] == len(corpus["cases"]) == count
    assert corpus["counts"] == COUNTS[kind]
    assert corpus["historical_commit"] == provenance["historical_commit"] == PIN
    assert [row["id"] for row in corpus["cases"]] == [f"{kind}-{i:03d}" for i in range(1, count + 1)]
    decoded = {}
    for key, raw in corpus["chunks"].items():
        decoded[key] = base64.b64decode(raw, validate=True)
        assert sha(decoded[key]) == key
    blobs = {}
    for key, blob in corpus["blobs"].items():
        raw = b"".join(decoded[key] for key in blob["chunks"])
        assert len(raw) == blob["length"] and sha(raw) == key
        blobs[key] = raw
    for key, raw in corpus["trees"].items():
        assert sha(raw.encode()) == key
        entries = json.loads(raw)
        assert entries[0]["path"] == "." and entries[0]["kind"] == "directory"
        assert len({entry["path"] for entry in entries}) == len(entries)
        for entry in entries:
            assert not Path(entry["path"]).is_absolute() and ".." not in Path(entry["path"]).parts
            if entry["kind"] == "file":
                assert entry["blob"] in blobs
    trees = {key: json.loads(raw) for key, raw in corpus["trees"].items()}

    def content(tree):
        return {entry["path"]: {k: v for k, v in entry.items() if k != "mtime_ns"}
                for entry in trees[tree]}

    def canonical(value):
        return json.dumps(value, sort_keys=True, ensure_ascii=False, separators=(",", ":"), allow_nan=False).encode()

    def verify_view(view):
        assert sha(blobs[view["tasks"]]) == view["revision"].rsplit(":", 1)[1]
        assert view["revision"].startswith(f"tasks-ledger:v1:{view['workspace_id']}:{view['epoch_id']}:")
        assert canonical(json.loads(blobs[view["tasks"]])) == blobs[view["tasks"]]
        assert view["projection"] in blobs

    def replace_once(raw, old, new):
        assert raw.count(old) == 1
        return raw.replace(old, new, 1)
    counts = {}
    original = [json.loads(line) for line in blobs[corpus["original_stdout"]].splitlines()]
    assert len(original) == count + 1
    scenario_manifest = []
    for ordinal, envelope_ in enumerate(corpus["cases"]):
        assert sha(envelope_["json"].encode()) == envelope_["sha256"]
        row = json.loads(envelope_["json"])
        assert row["id"] == envelope_["id"]
        emitted = json.loads(row["original_json"])
        assert encoded(emitted) == encoded(original[ordinal])
        assert encoded(row["request"]) == encoded({k: v for k, v in emitted.items() if k != "path"})
        for slot in ("input", "output", "input_oracle"):
            assert row[slot] in corpus["trees"]
        assert content(row["input"]) == content(row["input_oracle"]), row["id"]
        expected = row["request"]["expected"]
        if expected not in ("profile", "profile_refusal"):
            assert row["python_result"] == expected
        if row["view"] is not None:
            verify_view(row["view"])
        if kind == "confirmation":
            assert row["action_output"] == row["output"]
            if row["request"]["action"] is None:
                assert content(row["input"]) == content(row["output"]), row["id"]
        elif expected in ("refusal", "prepared"):
            if row["id"] == "activation-019":
                # Original Python accepts the surrogate through record checking
                # and leaves pending directories/backup when encoding fails.
                # The pinned Rust parent explicitly required no native effects.
                assert row["request"]["label"] == "strict invalid source 6"
                assert content(row["input"]) != content(row["output"])
            else:
                assert content(row["input"]) == content(row["output"]), row["id"]
        elif expected == "ok" and row["request"]["operation"] != "abort":
            assert row["python_readback_verified"] is True
            output = content(row["output"])
            marker = json.loads(blobs[output["state/task-authority.json"]["blob"]])
            base = f"state/task-ledger/{marker['epoch_id']}"
            frame = blobs[output[base + "/frames/00000000000000000000.frame"]["blob"]]
            manifest_raw = blobs[output[base + "/manifest.json"]["blob"]]
            manifest = json.loads(manifest_raw)
            payload = blobs[row["baseline_payload"]]
            envelope_ = json.loads(frame)
            assert canonical(envelope_) + b"\n" == frame
            assert canonical(envelope_["payload"]) == payload
            assert type(envelope_["length"]) is int and envelope_["length"] == len(payload)
            assert envelope_["sha256"] == sha(payload)
            assert marker["manifest_digest"] == sha(manifest_raw)
            assert marker["baseline_digest"] == manifest["baseline_digest"] == sha(frame)
            assert marker["workspace_id"] == manifest["workspace_id"] == envelope_["payload"]["workspace_id"]
            assert marker["epoch_id"] == manifest["epoch_id"] == envelope_["payload"]["epoch_id"]
            assert type(manifest["source_present"]) is bool
            source = blobs[output[base + "/baseline.tasks.bytes"]["blob"]] if manifest["source_present"] else b""
            assert manifest["source_digest"] == sha(source) and manifest["source_length"] == len(source)
            # Exercise exactly the Rust expected-byte substitution algorithm with
            # synthetic UUID metadata. This is static template validation, not a
            # native output capture or a replacement of semantic payload fields.
            if row["request"]["operation"] == "import":
                def ids(raw):
                    return raw.replace(marker["workspace_id"].encode(), b"11111111111141118111111111111111").replace(marker["epoch_id"].encode(), b"22222222222242228222222222222222")
                new_payload = ids(payload)
                assert len(new_payload) == len(payload)
                new_frame = replace_once(ids(frame), b'"sha256":"' + sha(payload).encode() + b'"', b'"sha256":"' + sha(new_payload).encode() + b'"')
                new_manifest = replace_once(ids(manifest_raw), sha(frame).encode(), sha(new_frame).encode())
                new_marker = replace_once(replace_once(ids(blobs[output["state/task-authority.json"]["blob"]]), sha(frame).encode(), sha(new_frame).encode()), sha(manifest_raw).encode(), sha(new_manifest).encode())
                assert json.loads(new_frame)["sha256"] == sha(canonical(json.loads(new_frame)["payload"]))
                assert json.loads(new_manifest)["baseline_digest"] == sha(new_frame)
                assert json.loads(new_marker)["manifest_digest"] == sha(new_manifest)
        if "roundtrip" in row:
            assert row["request"]["roundtrip"] is True
            verify_view(row["roundtrip"]["view"])
            assert row["roundtrip"]["resumed_revision"] == row["view"]["revision"]
        category = row["request"]["category"]
        counts[category] = counts.get(category, 0) + 1
        scenario_manifest.append(dict(id=row["id"], **row["request"]))
    assert counts == COUNTS[kind]
    assert scenario_manifest == provenance["scenario_manifest"]
    assert len(corpus["locks"]) == 3
    for lock in corpus["locks"]:
        before, after = content(lock["input"]), content(lock["output"])
        assert before["state/.workspace.lock"] == after["state/.workspace.lock"]
        assert before["."] == after["."]
        for path in before.keys() & after.keys():
            assert before[path]["kind"] == after[path]["kind"]
    for path, digest in provenance["source_sha256"].items():
        assert sha(subprocess.check_output(["git", "show", f"{PIN}:{path}"], cwd=project)) == digest


def verify_auxiliaries(project):
    for path, names in {
        "tests/baseline_activation.rs": ["native_activation_directory_mode_probe", "activation_directory_modes_are_umask_scoped", "native_activation_probe"],
        "tests/authority_confirmation.rs": ["native_confirmation_probe", "inherited_workspace_guard_requires_a_regular_marker_not_parsed_configuration"],
    }.items():
        original = subprocess.check_output(["git", "show", f"{PIN}:{path}"], cwd=project).decode()
        current = (project / path).read_text()
        for name in names:
            pattern = rf"(?ms)^fn {name}\(.*?^}}\n"
            assert re.search(pattern, original)[0] == re.search(pattern, current)[0], name


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--historical-commit", required=True, choices=[PIN])
    parser.add_argument("--check", action="store_true")
    parser.add_argument("--capture-child", nargs=3, help=argparse.SUPPRESS)
    args = parser.parse_args()
    assert sys.version_info[:3] == (3, 14, 8) and sys.flags.isolated and sys.dont_write_bytecode
    if args.capture_child:
        archive, root, kind = args.capture_child
        capture(Path(archive), Path(root), kind)
        return
    project = Path(__file__).resolve().parents[1]
    destination = project / "tests/retirement/fixtures"
    if args.check:
        for kind in HARNESSES:
            path = destination / f"integration_authority_{kind}.json"
            provenance = json.loads(path.with_name(f"integration_authority_{kind}_provenance.json").read_bytes())
            raw = path.read_bytes()
            assert sha(raw) == provenance["corpus_sha256"]
            assert sha(Path(__file__).read_bytes()) == provenance["capture_tool_sha256"]
            validate(json.loads(raw), provenance, project)
            print(f"{kind}: complete rows, inputs, Python expected effects and source provenance verified")
        verify_auxiliaries(project)
        print("all five original auxiliary native probe/test bodies unchanged")
        return
    cache = Path(os.environ.get("XDG_CACHE_HOME", Path.home() / ".cache")) / "agent-test-runs"
    assert cache.is_dir() and not any(cache.resolve().is_relative_to(path) for path in map(Path, ("/tmp", "/dev/shm")))
    assert shutil.disk_usage(cache).free > 1024 * 1024 * 1024

    def interrupted(signum, _frame):
        raise KeyboardInterrupt(f"signal {signum}")

    signal.signal(signal.SIGINT, interrupted)
    signal.signal(signal.SIGTERM, interrupted)
    with tempfile.TemporaryDirectory(prefix="integration-authority-sdk-", dir=cache) as temporary:
        run = Path(temporary)
        archive = run / "archive"
        archive.mkdir()
        raw_archive = subprocess.check_output(["git", "archive", PIN], cwd=project)
        with tarfile.open(fileobj=io.BytesIO(raw_archive)) as tar:
            for member in tar:
                if "__pycache__" not in Path(member.name).parts and not member.name.endswith(".pyc"):
                    tar.extract(member, archive, filter="data")
        assert not list(archive.rglob("*.pyc"))
        paths = subprocess.check_output(["git", "ls-tree", "-r", "--name-only", PIN, "runner", "tests"], cwd=project).decode().splitlines()
        paths = [path for path in paths if path.endswith(".py") or path in (
            "tests/baseline_activation.rs", "tests/authority_confirmation.rs")]
        pins = {}
        for path in paths:
            original = subprocess.check_output(["git", "show", f"{PIN}:{path}"], cwd=project)
            assert (archive / path).read_bytes() == original, path
            pins[path] = sha(original)
        assert sum(path.startswith("runner/") for path in pins) == 25
        assert all(path in pins for path in HARNESSES.values())
        for kind in HARNESSES:
            workspace = run / kind
            workspace.mkdir()
            env = dict(PATH="/usr/bin", LANG="C.UTF-8", LC_ALL="C.UTF-8", HOME=str(run),
                       TMPDIR=str(run), COVEN_MULTIPLEXER="", PYTHONINTMAXSTRDIGITS="4300")
            stdout, stderr = run / f"{kind}.stdout", run / f"{kind}.stderr"
            with stdout.open("wb") as out, stderr.open("wb") as err:
                child = subprocess.Popen([sys.executable, "-I", "-B", str(Path(__file__).resolve()),
                                          "--historical-commit", PIN, "--capture-child", str(archive), str(workspace), kind],
                                         cwd=archive, env=env, stdout=out, stderr=err, start_new_session=True)
                try:
                    assert child.wait(timeout=180) == 0, stderr.read_text()
                finally:
                    if child.poll() is None:
                        os.killpg(child.pid, signal.SIGKILL)
                    child.wait()
            corpus = json.loads(stdout.read_bytes())
            raw = encoded(corpus)
            provenance = dict(schema_version=1, historical_commit=PIN, source_sha256=pins,
                              capture_tool_sha256=sha(Path(__file__).read_bytes()), corpus_sha256=sha(raw),
                              interpreter=dict(version=sys.version, sha256=sha(Path(sys.executable).read_bytes()), isolated=True, bytecode=False),
                              metadata_fix="none; all historical UUIDs/times retained",
                              scenario_manifest=[dict(id=row["id"], **json.loads(row["json"])["request"]) for row in corpus["cases"]],
                              lock_disposition=dict(original_helper_sha256=pins[HARNESSES[kind]],
                                  original_parent_sha256=pins[f"tests/{'baseline_activation' if kind == 'activation' else 'authority_confirmation'}.rs"],
                                  approval="parent-approved historical Python-first/native-first qualification; no race outputs captured",
                                  current="six live independent libc/self-exec lock orders with correlated barriers, real SDK probes, busy/inode/death/reap checks; historical protocol mutations are explicit fixture windows"),
                              readback_disposition="historical Python readback, resume and mixed add/assign histories captured; current native activation/resume and independent historical followup replay; no claim of live legacy Python qualification",
                              native_effect_dispositions={
                                  "activation-019": "strict surrogate refusal: historical Python leaves pending directories/raw backup; original native parent requires unchanged input namespace",
                                  "import:profile": "all four original bounded/wrapped profile cases refuse before native publication; historical Python outcome and any partial artifacts retained separately",
                                  "import:ok": "only the three newly introduced native ledger directories request 0700, unlike historical Python mkdir 0755; existing directories/modes and source backup modes unchanged; original four umask/SGID probes retained",
                                  "uuid_slots": "fresh import workspace/epoch UUIDv4 and abort archive UUIDv4 only; rehash captured expected payload/frame/manifest bytes, never observed native bytes or native expected-value encoder"},
                              environment={**env, "HOME": "owned run", "TMPDIR": "owned disk-backed run"})
            validate(corpus, provenance, project)
            (destination / f"integration_authority_{kind}.json").write_bytes(raw)
            (destination / f"integration_authority_{kind}_provenance.json").write_bytes(encoded(provenance))
            print(f"{kind}: {corpus['total']} complete historical cases and 3 lock setups captured")
    print("owned capture run removed after all children reaped")


if __name__ == "__main__":
    main()
