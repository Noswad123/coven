"""Static, bytecode-free capture integrity check; does not run a native binary."""
import ast
import base64
from collections import Counter
import hashlib
import json
from pathlib import Path


def sha(raw):
    return hashlib.sha256(raw).hexdigest()


root = Path(__file__).resolve().parents[2]
base = root / "tests/retirement/fixtures"
raw = (base / "integration_execution_maintenance.json").read_bytes()
provenance = json.loads((base / "integration_execution_maintenance_provenance.json").read_bytes())
manifest_raw = (base / "integration_execution_maintenance_manifest.json").read_bytes()
manifest, corpus = json.loads(manifest_raw), json.loads(raw)
assert provenance["corpus_sha256"] == sha(raw)
assert provenance["manifest_sha256"] == sha(manifest_raw)
driver = (root / "tests/support/integration_execution_maintenance.rs").read_text()
for digest in (sha(raw), sha(manifest_raw), sha((base / "integration_execution_maintenance_provenance.json").read_bytes())):
    assert digest in driver, "native corpus/provenance/manifest pin must match the independent capture"
tool = root / "tools/freeze_integration_maintenance.py"
assert provenance["capture_tool_sha256"] == sha(tool.read_bytes())
ast.parse(tool.read_bytes())
pins = provenance["source_sha256"]
assert len([path for path in pins if path.startswith("runner/") and path.endswith(".py")]) == 25
assert provenance["repeats"] == 2 and provenance["complete_capture_byte_equal"]
assert len(corpus["rows"]) == 213 and len(corpus["activities"]) == 229
assert Counter(row["category"] for row in corpus["activities"]) == corpus["summary"]["categories"]
assert manifest["summary"] == corpus["summary"]
assert [row["id"] for row in manifest["activities"]] == [row["id"] for row in corpus["activities"]]
assert provenance["row_ids"] == [row["id"] for row in corpus["rows"]]
assert len(set(row["id"] for row in corpus["activities"])) == 229
blobs = {}
for key, recipe in corpus["blobs"].items():
    data = b"".join(base64.b64decode(part["literal"], validate=True) if "literal" in part else
                    base64.b64decode(part["repeat"], validate=True) * part["count"] for part in recipe["segments"])
    assert len(data) == recipe["bytes"] and sha(data) == key
    blobs[key] = data
for key, node in corpus["nodes"].items():
    assert sha((json.dumps(node, ensure_ascii=True, sort_keys=True, separators=(",", ":")) + "\n").encode("ascii")) == key
    assert not Path(node["path"]).is_absolute() and ".." not in Path(node["path"]).parts
    if node["kind"] == "file":
        assert node["blob"] in blobs
for key, tree in corpus["trees"].items():
    assert sha((json.dumps(tree, separators=(",", ":")) + "\n").encode("ascii")) == key
    assert len(tree) == len(set(corpus["nodes"][node]["path"] for node in tree))
    assert corpus["nodes"][tree[0]]["path"] == ""
for row in corpus["rows"]:
    assert row["before"] in corpus["trees"] and row["after"] in corpus["trees"]
    for stream in ("stdout", "stderr"):
        assert row[stream] in blobs
    if row["effect"] == "cancel" and row["code"] == 0:
        assert len([part for part in row["control_template"] if "slot" in part]) == 4
        assert len([part for part in row["report_template"] if "slot" in part]) == 7
        assert len([part for part in row["stdout_template"] if "slot" in part]) == 3
for activity in corpus["activities"]:
    if activity["kind"] == "race":
        assert len(activity["variants"]) == 2
        for variant in activity["variants"]:
            control = json.loads(blobs[variant["control"]])
            effect = control["history"][-1]["effect"]
            slots = {"cancel_id": effect["cancel_id"], "cancelled_at": effect["cancelled_at"]}
            rebuilt = b"".join(blobs[part["blob"]] if "blob" in part else slots[part["slot"]].encode() for part in variant["control_template"])
            assert rebuilt == blobs[variant["control"]]
            revision = variant["revision_prefix"] + sha(rebuilt[:-1])
            assert json.loads(blobs[variant["stdout"]])["delivery"]["current_revision"] == revision
summary = json.loads(blobs[corpus["original_summary_stdout"]])
assert summary["cases"] == 229 and summary["cli_cases"] == 210 and not summary["failures"]
assert summary["oracle_only"] and not summary["native_executed"]
inventory_raw = (base / "integration_execution_inventory.json").read_bytes()
assert sha(inventory_raw) == manifest["inventory_sha256"]
original = next(row for row in json.loads(inventory_raw)["captures"] if row["driver"] == "_execution_maintenance_parity.py")
for repeat in original["repeats"]:
    assert len(repeat["calls"]) == 213
    assert [row["name"] for row in repeat["calls"] if row["function"] == "Suite.check"] == [row["id"] for row in corpus["rows"] if row["kind"] == "cli"]
print(json.dumps({"rows": 213, "activities": 229, "manifest_sha256": sha(manifest_raw), "corpus_sha256": sha(raw),
                  "provenance_sha256": sha((base / "integration_execution_maintenance_provenance.json").read_bytes()),
                  "source_pins": len(pins), "blobs": len(blobs), "trees": len(corpus["trees"]),
                  "original_stdout_sha256": corpus["original_summary_stdout"]}, sort_keys=True))
