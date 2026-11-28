"""Static full-corpus checks. No candidate CLI, compiler or live runner imports."""

import base64
from collections import Counter
import hashlib
import json
from pathlib import Path, PurePosixPath
import unittest

ROOT = Path(__file__).resolve().parents[2]
FIXTURES = ROOT / "tests/retirement/fixtures"
PIN = "a6ab8bfa27a069e21bb6126c1a40f453b5dae252"
REFERENCES = {
    "authority": "377a5389f70f5e236d82d7609bfbd10023d3fd4ffda5ba76721bebd78022bc8e",
    "v2": "bc23b8aefd44c1c2526822978b2a07605f06c84071f1305b9f20140dabf5d106",
}


def sha(raw):
    return hashlib.sha256(raw).hexdigest()


def encoded(value):
    return (json.dumps(value, ensure_ascii=True, sort_keys=True, separators=(",", ":")) + "\n").encode("ascii")


def expand(recipe):
    raw = b"".join(base64.b64decode(segment["literal"], validate=True) if "literal" in segment else
                   base64.b64decode(segment["repeat"], validate=True) * segment["count"] for segment in recipe["segments"])
    assert len(raw) == recipe["bytes"]
    return raw


class FullCaptureChecks(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.corpora, cls.provenance = {}, {}
        for family in REFERENCES:
            cls.corpora[family] = json.loads((FIXTURES / f"integration_execution_{family}.json").read_bytes())
            cls.provenance[family] = json.loads((FIXTURES / f"integration_execution_{family}_provenance.json").read_bytes())

    def test_independent_pins_and_complete_repeats(self):
        tool = ROOT / "tools/freeze_integration_execution_authority.py"
        for family, corpus in self.corpora.items():
            proof = self.provenance[family]
            self.assertEqual(sha((FIXTURES / f"integration_execution_{family}.json").read_bytes()), REFERENCES[family])
            self.assertEqual(proof["corpus_sha256"], REFERENCES[family])
            self.assertEqual(proof["capture_tool_sha256"], sha(tool.read_bytes()))
            self.assertEqual(proof["historical_commit"], PIN)
            self.assertEqual(corpus["historical_commit"], PIN)
            self.assertEqual(proof["repeats"], 2)
            self.assertIs(proof["complete_capture_byte_equal"], True)
            self.assertEqual(sum(path.startswith("runner/") and path.endswith(".py") for path in proof["source_sha256"]), 25)
            self.assertEqual(proof["case_ids"], [row["id"] for row in corpus["cases"]])
            self.assertEqual(len(set(proof["case_ids"])), len(corpus["cases"]))

    def test_every_byte_recipe_and_tree_hash(self):
        for family, corpus in self.corpora.items():
            for key, recipe in corpus["blobs"].items():
                self.assertEqual(sha(expand(recipe)), key, (family, key))
            for key, node in corpus["nodes"].items():
                self.assertEqual(sha(encoded(node)), key)
                self.assertFalse(PurePosixPath(node["path"]).is_absolute())
                self.assertNotIn("..", PurePosixPath(node["path"]).parts)
                if node["kind"] == "file":
                    self.assertIn(node["blob"], corpus["blobs"])
                self.assertIn(node["kind"], ("directory", "file", "symlink", "fifo"))
            for key, tree in corpus["trees"].items():
                self.assertEqual(sha(encoded(tree)), key)
                paths = [corpus["nodes"][node]["path"] for node in tree]
                self.assertEqual(paths[0], "")
                self.assertEqual(len(set(paths)), len(paths))

    def test_exact_old_case_identities_and_category_counters(self):
        inventory = json.loads((FIXTURES / "integration_execution_inventory.json").read_bytes())
        for index, family in enumerate(REFERENCES):
            corpus = self.corpora[family]
            old = inventory["captures"][index]["repeats"][0]
            self.assertEqual(len(corpus["cases"]), (120, 175)[index])
            self.assertEqual(len(old["calls"]), len(corpus["cases"]))
            self.assertEqual(dict(Counter(row["category"] for row in corpus["cases"])), corpus["counts"])
            for row, original in zip(corpus["cases"], old["calls"], strict=True):
                self.assertEqual(row["id"], f"{original['ordinal']:03}:{PurePosixPath(original['workspace']['relative']).name}")
                self.assertEqual(row["workspace"], original["workspace"]["relative"])
                self.assertEqual(row["accepted"], original["accepted"])
                self.assertEqual(row["profile"], original.get("unsupported", original.get("profile")))
                self.assertEqual(row["no_python"], original["no_python"])
                self.assertEqual(row["before"], row["after"])
                self.assertIn(row["before"], corpus["trees"])
                self.assertEqual(row["argv"], ["execution", "history", {"root_relative": row["workspace"]}, "--json"])
                self.assertEqual(expand(corpus["blobs"][row["stdin"]]), b"")
                self.assertEqual(row["effects"]["absent_files"], "remain-absent")
                self.assertEqual(row["historical_check"]["exit"], 0)
                self.assertEqual(row["environment"]["TMPDIR"], {"fixture_parent_relative": ""})
                keys = {"PATH", "LANG", "TMPDIR", "COVEN_MULTIPLEXER"}
                if family == "v2" and row["no_python"]:
                    keys.add("PYTHONPATH")
                self.assertEqual(set(row["environment"]), keys)

    def test_full_python_protocol_and_precise_error_root_bindings(self):
        for family, corpus in self.corpora.items():
            proof = self.provenance[family]
            for row in corpus["cases"]:
                stderr = expand(corpus["blobs"][row["python_stderr"]])
                if "python_exception" in row:
                    message = row["python_exception"]["message"]
                    self.assertEqual(stderr, message.encode("utf-8"))
                    self.assertEqual(message.count("${HISTORICAL_ROOT}"), row["python_exception"]["root_binding_occurrences"])
                    for repeat in proof["capture_bindings"]:
                        original = message.replace("${HISTORICAL_ROOT}", repeat["root"]).encode("utf-8")
                        self.assertEqual(sha(original), repeat["stderr"][row["id"]]["sha256"])
                        self.assertEqual(len(original), repeat["stderr"][row["id"]]["bytes"])
                else:
                    self.assertEqual(stderr, b"")
                    stdout = expand(corpus["blobs"][row["python_stdout"]])
                    value = json.loads(stdout)
                    canonical = json.dumps(value, ensure_ascii=False, sort_keys=True, separators=(",", ":")).encode("utf-8")
                    self.assertEqual(canonical, expand(corpus["blobs"][row["python_report_canonical"]]))
            held = [row for row in corpus["cases"] if row["hold_workspace_lock"]]
            self.assertEqual(len(held), 0 if family == "authority" else 2)
            self.assertTrue(all(row["workspace"] == "held-lock" for row in held))

    def test_nested_workspace_is_distinct_from_invalid_backup_metadata(self):
        # The transport root is the result file's sibling tree, not necessarily
        # the workspace's immediate parent. Check every captured workspace.
        root = PurePosixPath("/owned/run/case/tree")
        result = root.parent / "sdk-result"
        for corpus in self.corpora.values():
            for row in corpus["cases"]:
                selected = PurePosixPath(row["workspace"])
                self.assertFalse(selected.is_absolute())
                self.assertNotIn("..", selected.parts)
                workspace = root / selected
                self.assertEqual(workspace.relative_to(result.parent / "tree"), selected)
                nodes = {corpus["nodes"][key]["path"]: corpus["nodes"][key]
                         for key in corpus["trees"][row["before"]]}
                self.assertEqual(nodes[str(selected)]["kind"], "directory")

        corpus = self.corpora["v2"]
        row = next(row for row in corpus["cases"] if row["id"] == "025:backup")
        self.assertEqual(row["workspace"], "metadata-backup_path-../backup")
        self.assertEqual(PurePosixPath(row["workspace"]).parts, ("metadata-backup_path-..", "backup"))
        self.assertNotEqual((root / row["workspace"]).parent, root)
        nodes = {corpus["nodes"][key]["path"]: corpus["nodes"][key]
                 for key in corpus["trees"][row["before"]]}
        control = nodes[row["workspace"] + "/state/execution/control.json"]
        payload = expand(corpus["blobs"][control["blob"]])
        self.assertEqual(json.loads(payload)["upgrade"]["backup_path"], "../backup")
        self.assertFalse(row["accepted"])
        self.assertFalse(row["profile"])
        self.assertEqual(row["category"], "corruption_refusals")
        self.assertEqual(row["sdk_contract"], "refusal")
        self.assertEqual(row["native_contract"], "nonzero-empty-stdout-original-diagnostic")

    def test_native_parents_have_no_script_driver(self):
        for path, name in (("execution_authority.rs", "python_execution_authority_history_and_refusal_parity"),
                           ("execution_v2_authority.rs", "python_execution_v2_authority_history_and_refusal_parity")):
            source = (ROOT / "tests" / path).read_text()
            self.assertIn("#[cfg(unix)]", source)
            self.assertIn("fn " + name + "()", source)
            self.assertIn("integration_execution_authority::run", source)
            self.assertNotIn("python3", source)
            self.assertNotIn("#[ignore]", source)


if __name__ == "__main__":
    import sys
    sys.set_int_max_str_digits(4300)
    unittest.main()
