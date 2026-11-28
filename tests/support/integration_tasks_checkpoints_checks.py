"""Static/capture integrity gate; no Cargo, native CLI, or historical imports."""
import base64
from collections import Counter
import hashlib
import json
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
FIXTURES = ROOT / "tests/retirement/fixtures"


def sha(raw):
    return hashlib.sha256(raw).hexdigest()


def encoded(value):
    return (json.dumps(value, ensure_ascii=True, sort_keys=True, separators=(",", ":")) + "\n").encode()


def main():
    raw = (FIXTURES / "integration_tasks_checkpoints.json").read_bytes()
    proof_raw = (FIXTURES / "integration_tasks_checkpoints_provenance.json").read_bytes()
    proof, corpus = json.loads(proof_raw), json.loads(raw)
    assert sha(raw) == proof["corpus_sha256"]
    assert corpus["source_sha256"] == proof["source_sha256"]
    assert len(corpus["source_sha256"]) == 29
    assert sum(name.startswith("runner/") for name in corpus["source_sha256"]) == 25
    assert proof["capture_tool_sha256"] == sha((ROOT / "tools/freeze_integration_checkpoints.py").read_bytes())
    assert proof["business_logic_patches"] == [] and proof["repeat_capture_equal"]
    blobs = {}
    for key, recipe in corpus["blobs"].items():
        data = b"".join(base64.b64decode(part["literal"]) if "literal" in part else
                        base64.b64decode(part["repeat"]) * part["count"] for part in recipe["parts"])
        assert len(data) == recipe["length"] and sha(data) == key
        blobs[key] = data
    assert len(corpus["inventories"]) == len(proof["inventory_sha256"])
    for key, entries in corpus["inventories"].items():
        assert sha(encoded(entries)) == key == proof["inventory_sha256"][key]
        paths = [base64.b64decode(entry["path"]) for entry in entries]
        assert paths[0] == b"." and len(set(paths)) == len(paths)
        for entry in entries:
            assert all(field in entry for field in ("mode", "device", "inode", "mtime_ns", "uid", "gid", "nlink"))
            if entry["kind"] == "file":
                assert entry["blob"] in blobs
    for suite, data in corpus["suites"].items():
        rows = data["cases"]
        assert len(rows) == data["summary"]["cases"] == {"workspace": 403, "guidance": 177}[suite]
        ids = [row["id"] for row in rows]
        assert ids == data["ids"] == proof["manifests"][suite]["ids"] and len(set(ids)) == len(ids)
        assert [sha(encoded(row)) for row in rows] == proof["row_sha256"][suite]
        assert json.loads(blobs[data["original_stdout"]]) == data["summary"] == proof["manifests"][suite]["summary"]
        counts = Counter()
        for row in rows:
            assert row["inventory"] == row["after_inventory"] and row["repeat_equal"]
            assert row["inventory"] in corpus["inventories"]
            assert row["argv"] and base64.b64decode(row["cwd"]).startswith(corpus["captured_root"].encode())
            native, reference = row["native"], row["reference"]
            if reference is None:
                assert row["id"] == "unsupported-mutation" and native["parser"]
            else:
                assert reference["stdout"] in blobs and reference["stderr"] in blobs
            assert native["stdout"] in blobs
            counts[row["category"]] += 1
            if native["profile"]:
                assert native["error"] == native["profile"]
                if suite == "workspace":
                    counts["profile_python_success" if reference["code"] == 0 else "profile_python_error"] += 1
                if native["parser"]:
                    counts["profile_parser_refusals"] += 1
            if row["permission"]:
                counts["permission_python_uncaught" if reference["code"] == "uncaught_permission_error" else "permission_python_cwd_selected"] += 1
        assert counts == data["summary"]["counts"]
        print(json.dumps(dict(suite=suite, cases=len(rows), counts=counts), sort_keys=True))
    print(json.dumps(dict(corpus_sha256=sha(raw), provenance_sha256=sha(proof_raw),
                          inventories=len(corpus["inventories"]), blobs=len(blobs)), sort_keys=True))


if __name__ == "__main__":
    main()
