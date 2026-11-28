"""Static corpus checks and optional historical-only relocated fixture replay.

No native compilation or native invocation. Use Python 3.14.8 -I -B.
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
import stat
import sys
from unittest.mock import patch

PROJECT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location(
    "readonly_capture", PROJECT / "tools/freeze_integration_observation_readonly.py")
CAPTURE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(CAPTURE)


def checked(corpus, proof):
    assert proof["historical_commit"] == corpus["historical_commit"] == CAPTURE.PIN
    assert proof["capture_tool_sha256"] == CAPTURE.sha(Path(SPEC.origin).read_bytes())
    assert len(proof["source_sha256"]) == 27
    assert proof["source_sha256"] == corpus["source_sha256"]
    assert proof["counted_cases"] == 109 and proof["cli_invocations"] == 118
    assert [(r["scenario"], r["counted"]) for r in corpus["cases"]] == CAPTURE.manifest()
    assert [r["scenario"] for r in corpus["cases"]] == proof["scenario_ids"]
    assert [r["scenario"] for r in corpus["cases"] if not r["counted"]] == proof["uncounted_guards"]
    ready, active = {}, set()
    def expand(identity):
        if identity in ready:
            return ready[identity]
        assert identity not in active
        active.add(identity)
        recipe = corpus["blobs"][identity]
        raw = bytearray()
        for part in recipe["parts"]:
            if set(part) == {"literal"}:
                raw.extend(base64.b64decode(part["literal"], validate=True))
            elif set(part) == {"repeat", "count"}:
                raw.extend(base64.b64decode(part["repeat"], validate=True) * part["count"])
            else:
                assert set(part) == {"blob", "offset", "length"}
                source = expand(part["blob"])
                raw.extend(source[part["offset"]:part["offset"] + part["length"]])
        assert len(raw) == recipe["length"] and CAPTURE.sha(raw) == identity
        active.remove(identity)
        ready[identity] = bytes(raw)
        return ready[identity]
    for identity in corpus["blobs"]:
        expand(identity)
    assert json.loads(expand(corpus["original_stdout"])) == corpus["original_summary"]
    assert set(proof["inventory_sha256"]) == set(corpus["inventories"])
    for identity, entries in corpus["inventories"].items():
        assert CAPTURE.sha(CAPTURE.encoded(entries)) == identity == proof["inventory_sha256"][identity]
        names = set()
        for entry in entries:
            raw = base64.b64decode(entry["path"], validate=True)
            assert raw not in names and raw and not raw.startswith(b"/") and b".." not in raw.split(b"/")
            names.add(raw)
            assert entry["kind"] in {"file", "directory", "symlink", "fifo"}
            if entry["kind"] == "file":
                expand(entry["blob"])
    for index, row in enumerate(corpus["cases"], 1):
        assert row["id"] == f"readonly-{index:03}"
        assert CAPTURE.sha(CAPTURE.encoded(row)) == proof["row_sha256"][row["id"]]
        assert row["inventory"] == row["after_inventory"]
        assert row["reference_no_effects"] is True
        for section in ("reference", "native"):
            expand(row[section]["stdout"])
            expand(row[section]["stderr"])
        if row["profile"] == "complete-report-bytes":
            report = json.loads(expand(row["reference"]["stdout"]))
            for pointer in row["expected_root_bindings"]:
                target = report
                keys = pointer[1:].split("/")
                for key in keys[:-1]:
                    target = target[int(key)] if isinstance(target, list) else target[key]
                old = target[keys[-1]]
                assert old.startswith(corpus["captured_root"] + "/")
                target[keys[-1]] = CAPTURE.TOKEN + old[len(corpus["captured_root"]):]
            assert CAPTURE.native_presentation(report) == expand(row["native"]["stdout"])
        if row["scenario"] == "non-utf8-workspace":
            historical = json.loads(expand(row["reference"]["stdout"]))
            assert historical["handoff"]["task"]["id"] == row["non_utf8_task_id"]
            assert "\udcff" in historical["artifact_path"]
    return ready


def replay(corpus, blobs, archive, run):
    pins = CAPTURE.verify(PROJECT, archive)
    assert pins == corpus["source_sha256"]
    sys.path.insert(0, str(archive))
    from runner import coven
    root = run / "relocated-reference"
    assert not root.exists()
    def audit(event, args):
        assert event not in {"subprocess.Popen", "os.system", "socket.__new__", "sqlite3.connect", "urllib.Request"}, event
    sys.addaudithook(audit)

    def snapshot():
        result = {}
        def visit(path):
            info = path.lstat()
            data = (path.read_bytes() if stat.S_ISREG(info.st_mode) else
                    os.readlink(path) if stat.S_ISLNK(info.st_mode) else None)
            result[os.fsencode(path.relative_to(root))] = (info.st_mode, info.st_dev, info.st_ino,
                info.st_nlink, info.st_uid, info.st_gid, info.st_mtime_ns, data)
            if stat.S_ISDIR(info.st_mode):
                for child in path.iterdir():
                    visit(child)
        visit(root)
        return result

    try:
        for row in corpus["cases"]:
            if root.exists():
                shutil.rmtree(root)
            root.mkdir()
            for entry in corpus["inventories"][row["inventory"]]:
                name = os.fsdecode(base64.b64decode(entry["path"]))
                path = root / name
                if entry["kind"] == "directory":
                    if name != ".":
                        path.mkdir()
                elif entry["kind"] == "file":
                    raw = blobs[entry["blob"]]
                    with path.open("wb") as output:
                        if raw and not any(raw):
                            output.truncate(len(raw))
                        else:
                            output.write(raw)
                elif entry["kind"] == "fifo":
                    os.mkfifo(path, entry["mode"])
                else:
                    target = os.fsdecode(base64.b64decode(entry["target"]))
                    path.symlink_to(root / target if entry["target_root"] else target)
                if entry["kind"] != "symlink":
                    path.chmod(entry["mode"])
            argv = [str(root / os.fsdecode(base64.b64decode(a["path"]))) if "path" in a else
                    os.fsdecode(base64.b64decode(a["literal"])) for a in row["argv"]]
            out, err = io.StringIO(), io.StringIO()
            before = snapshot()
            environment = dict(PATH=str(root / "no-executables"), COVEN_HOME="/absent") if row["empty_path"] else dict(
                PATH=str(root / "no-executables"), HOME=str(root), TMPDIR=str(root),
                LANG="C.UTF-8", LC_ALL="C.UTF-8", COVEN_MULTIPLEXER="")
            with contextlib.chdir(root), patch.object(sys, "argv", [str(archive / CAPTURE.HARNESS)]), \
                 patch.dict(os.environ, environment, clear=True), \
                 contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
                try:
                    code = coven.main(argv)
                except SystemExit as exc:
                    code = exc.code
            assert snapshot() == before, row["scenario"]
            assert code == row["reference"]["code"], row["scenario"]
            expected = blobs[row["reference"]["stdout"]]
            if code == 0:
                report = json.loads(expected)
                targets = report.get("collections", []) if "collections" in report else [report]
                for target in targets:
                    if "artifact_path" in target:
                        target["artifact_path"] = str(root) + target["artifact_path"][len(corpus["captured_root"]):]
                expected = (json.dumps(report, ensure_ascii=True, allow_nan=False) + "\n").encode("ascii")
            assert out.getvalue().encode("ascii") == expected, row["scenario"]
            expected_error = blobs[row["reference"]["stderr"]]
            if row["scenario"] == "fifo":
                assert expected_error == (f"[ERROR] {corpus['captured_root']}/fifo: expected a regular file\n").encode()
                expected_error = f"[ERROR] {root}/fifo: expected a regular file\n".encode()
            assert err.getvalue().encode("ascii") == expected_error, row["scenario"]
    finally:
        if root.exists():
            shutil.rmtree(root)
    print("relocated historical-only replay: all 118 reference streams and complete no-effect snapshots matched")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--historical-root", type=Path)
    parser.add_argument("--output-root", type=Path)
    args = parser.parse_args()
    assert sys.version_info[:3] == (3, 14, 8) and sys.flags.isolated and sys.dont_write_bytecode
    fixture = PROJECT / "tests/retirement/fixtures/integration_observation_readonly.json"
    raw = fixture.read_bytes()
    proof_raw = fixture.with_name("integration_observation_readonly_provenance.json").read_bytes()
    proof = json.loads(proof_raw)
    native = (PROJECT / "tests/support/integration_observation_readonly.rs").read_text()
    assert re.search(r'const PROVENANCE_SHA256: &str = "([0-9a-f]{64})";', native).group(1) == CAPTURE.sha(proof_raw)
    assert CAPTURE.sha(raw) == proof["corpus_sha256"]
    corpus = json.loads(raw)
    blobs = checked(corpus, proof)
    print(f"verified 109 counted cases, 118 rows, {len(blobs)} byte recipes, {len(corpus['inventories'])} inventories")
    if args.historical_root:
        assert args.output_root is not None
        cache = Path(os.environ.get("XDG_CACHE_HOME", Path.home() / ".cache")) / "agent-test-runs"
        run = args.output_root.resolve(strict=True)
        assert run != cache.resolve() and run.is_relative_to(cache.resolve(strict=True))
        assert Path(os.environ["TMPDIR"]).resolve(strict=True).is_relative_to(run)
        replay(corpus, blobs, args.historical_root.resolve(strict=True), run)


if __name__ == "__main__":
    main()
