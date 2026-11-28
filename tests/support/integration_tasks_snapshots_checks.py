#!/usr/bin/env python3
"""Bytecode-free static capture validation; imports neither runner nor native code."""
import base64
import hashlib
import json
from pathlib import Path
import re
import sys


def main():
    assert sys.flags.isolated and sys.dont_write_bytecode
    sys.set_int_max_str_digits(4300)
    project = Path(__file__).resolve().parents[2]
    fixtures = project / "tests/retirement/fixtures"
    raw = (fixtures / "integration_tasks_snapshots.json").read_bytes()
    proof_raw = (fixtures / "integration_tasks_snapshots_provenance.json").read_bytes()
    corpus, proof = json.loads(raw), json.loads(proof_raw)
    sha = lambda value: hashlib.sha256(value).hexdigest()
    driver = (project / "tests/support/integration_tasks_snapshots.rs").read_text()
    assert re.search(r'const PROOF_SHA: &str =\s*"([0-9a-f]{64})";', driver)[1] == sha(proof_raw)
    assert sha(raw) == proof["corpus_sha256"]
    assert proof["native_goldens"] is False and proof["repeat_equivalent"] is True
    assert sha((project / "tools/freeze_integration_task_snapshots.py").read_bytes()) == proof["capture_tool_sha256"]
    blobs = {}
    for digest, recipe in corpus["blobs"].items():
        data = b"".join(base64.b64decode(part["literal"]) if "literal" in part else
                        base64.b64decode(part["repeat"])*part["count"] for part in recipe["parts"])
        assert len(data) == recipe["length"] and sha(data) == digest
        needle = corpus["captured_root"].encode()
        assert [match.start() for match in re.finditer(re.escape(needle), data)] == recipe["root_slots"]
        blobs[digest] = data
    trees = {}
    for digest, tree_json in corpus["trees"].items():
        assert sha(tree_json.encode()) == digest
        entries = json.loads(tree_json)
        assert len({entry["path"] for entry in entries}) == len(entries)
        trees[digest] = {entry["path"]: entry for entry in entries}
        for entry in entries:
            assert entry["mtime_ns"] > 0
            if entry["kind"] == "file":
                assert entry["blob"] in blobs
    successes = set(range(1, 10)) | {21, 22, 33, 34, 35, 36, 43}
    counts = {}
    assert len(corpus["cases"]) == 43 and len(corpus["guards"]) == 10
    for ordinal, row in enumerate(corpus["cases"], 1):
        assert row["id"] == f"snapshot-{ordinal:02}"
        assert row["input"] == row["output"]
        assert {key: row[key] for key in ("id", "scenario", "category", "original_line")} == proof["scenario_manifest"][ordinal-1]
        counts[row["category"]] = counts.get(row["category"], 0) + 1
        streams = row["python"]
        if streams is None:
            assert ordinal in range(37, 43)
            continue
        assert (streams["code"] == 0) == (ordinal in successes), row["id"]
        if streams["canonical"] is not None:
            expected = json.dumps(json.loads(blobs[streams["stdout"]]), sort_keys=True,
                                  ensure_ascii=False, allow_nan=False, separators=(",", ":")).encode()
            assert expected == blobs[streams["canonical"]]
        if ordinal <= 36 and streams["code"] == 0:
            workspace = row["workspace"]
            if ordinal in (35, 36):
                workspace = corpus["captured_root"] + "/chosen-home/real"
            relative = workspace.removeprefix(corpus["captured_root"] + "/") + "/state/tasks.json"
            entry = trees[row["input"]].get(relative)
            revision = "tasks-missing:v1" if entry is None else "tasks-sha256:" + sha(blobs[entry["blob"]])
            assert json.loads(blobs[streams["stdout"]])["revision"] == revision
    assert counts == proof["category_counts"] == {
        "snapshot": 23, "preflight": 10, "tool-free": 1,
        "root-expansion": 3, "authority-precedence": 5, "active-ledger": 1,
    }
    for row in corpus["guards"]:
        assert row["input"] == row["output"]
        assert row["python"]["stdout"] in blobs and row["python"]["stderr"] in blobs
    assert all(call["result"]["stdout"] in blobs and call["result"]["stderr"] in blobs
               and call["input"] in trees and call["output"] in trees for call in corpus["invocations"])
    assert not (project / "tests/_task_snapshot_parity.py").exists()
    print("43 ordered cases + 10 uncounted guards: complete trees/streams, literal revisions, canonical bytes and native provenance pin verified")


if __name__ == "__main__":
    main()
