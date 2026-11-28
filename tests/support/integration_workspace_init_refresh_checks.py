"""Static integrity check only; does not run the application or a Rust compiler."""
import base64
from collections import Counter
import hashlib
import json
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
FIXTURES = ROOT / "tests/retirement/fixtures"


def sha(raw):
    return hashlib.sha256(raw).hexdigest()


def main():
    tool_hash = sha((ROOT / "tools/freeze_integration_init_refresh.py").read_bytes())
    for kind, count in (("init", 209), ("refresh", 192)):
        path = FIXTURES / f"integration_init_refresh_{kind}.json"
        raw = path.read_bytes()
        data = json.loads(raw)
        proof_raw = path.with_name(path.stem + "_provenance.json").read_bytes()
        proof = json.loads(proof_raw)
        assert proof["corpus_sha256"] == sha(raw)
        assert proof["capture_tool_sha256"] == tool_hash
        assert proof["historical_commit"] == "a6ab8bfa27a069e21bb6126c1a40f453b5dae252"
        assert proof["repeat_capture_equal"] and proof["business_logic_patches"] == []
        assert proof["interpreter"]["version"].startswith("3.14.8 ")
        assert proof["interpreter"]["isolated"] and not proof["interpreter"]["bytecode"]
        assert len([p for p in proof["source_sha256"] if p.startswith("runner/") and p.endswith(".py")]) == 25
        assert not data["original_failures"]
        assert len(data["manifest"]) == count
        assert dict(Counter(r["category"] for r in data["manifest"])) == data["counts"] == proof["counts"]
        ids = [r["id"] for r in data["rows"]]
        assert ids == proof["row_ids"] and len(ids) == len(set(ids))
        scenarios = {r["category"] + "/" + r["label"] for r in data["manifest"]}
        for key, blob in data["blobs"].items():
            value = base64.b64decode(blob["base64"], validate=True)
            assert sha(value) == key and len(value) == blob["length"]
        trees = {}
        for key, text in data["trees"].items():
            assert sha(text.encode()) == key
            entries = json.loads(text)
            assert len(entries) == len({e["path"] for e in entries})
            for entry in entries:
                assert not Path(entry["path"]).is_absolute()
                assert not set(Path(entry["path"]).parts) & {".", ".."}
                if entry["kind"] == "file":
                    assert entry["blob"] in data["blobs"]
            trees[key] = entries
        for row in data["rows"]:
            assert row["scenario"] in scenarios
            assert row["input"] in trees and row["output"] in trees
            assert sha(row["streams"][1].encode()) == row["stdout_sha256"]
            assert sha(row["streams"][2].encode()) == row["stderr_sha256"]
            if row["streams"][0] != 0:
                assert not row["streams"][1] and row["streams"][2]
            assert row["scope"].startswith("@ROOT@/") and row["cwd"].startswith("@ROOT@/")
            assert row["umask"] in (0o022, 0o002, 0o027, 0o077)
        driver = (ROOT / "tests/support/integration_workspace_init_refresh.rs").read_text()
        assert sha(proof_raw) in driver
        print(f"{kind}: {count} captured scenarios, {len(ids)} ordered command observations, "
              f"{len(trees)} complete trees, {len(data['blobs'])} byte blobs; "
              f"corpus={sha(raw)} provenance={sha(proof_raw)}")
    for path in (ROOT / "tests/init.rs", ROOT / "tests/state_refresh.rs"):
        assert "python3" not in path.read_text()
    assert not (ROOT / "tests/_init_parity.py").exists()
    assert not (ROOT / "tests/_state_refresh_parity.py").exists()
    for blocks in (1, 32):
        value = hashlib.sha256()
        for _ in range(blocks):
            value.update(bytes(1024 * 1024))
        value.update(b"\0")
        print(f"original truncate recipe: {blocks} MiB + 1 zero bytes: {value.hexdigest()}")


if __name__ == "__main__":
    main()
