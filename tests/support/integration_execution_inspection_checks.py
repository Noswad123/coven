"""Static inspection capture checks; no candidate, compiler or live runner."""
import ast
import base64
from collections import Counter
import hashlib
import json
from pathlib import Path, PurePosixPath
import subprocess
import unittest

ROOT = Path(__file__).resolve().parents[2]
FIXTURES = ROOT / "tests/retirement/fixtures"
PIN = "a6ab8bfa27a069e21bb6126c1a40f453b5dae252"
REFERENCE = "ab5e15f64315d33789755914d20f9382bd9904838f084cfea11a25879527fa86"
PROOF_REFERENCE = "f1ba6f38c6ea23779c30be2822ea5ba972c20a2561a066b66a02cc233fb029af"


def sha(raw):
    return hashlib.sha256(raw).hexdigest()


def encoded(value):
    return (json.dumps(value, ensure_ascii=True, sort_keys=True, separators=(",", ":")) + "\n").encode("ascii")


def expand(recipe):
    raw = b"".join(base64.b64decode(segment["literal"], validate=True) if "literal" in segment else
                   base64.b64decode(segment["repeat"], validate=True) * segment["count"] for segment in recipe["segments"])
    assert len(raw) == recipe["bytes"]
    return raw


class InspectionChecks(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.raw = (FIXTURES / "integration_execution_inspection.json").read_bytes()
        cls.proof_raw = (FIXTURES / "integration_execution_inspection_provenance.json").read_bytes()
        cls.data, cls.proof = json.loads(cls.raw), json.loads(cls.proof_raw)
        cls.historical_source = subprocess.check_output(
            ["git", "show", f"{PIN}:tests/_execution_inspection_parity.py"], cwd=ROOT)

    def blob(self, key):
        return expand(self.data["blobs"][key])

    def test_independent_source_and_complete_capture_pins(self):
        self.assertEqual(sha(self.raw), REFERENCE)
        self.assertEqual(sha(self.proof_raw), PROOF_REFERENCE)
        self.assertEqual(self.proof["corpus_sha256"], REFERENCE)
        self.assertEqual(self.proof["historical_commit"], PIN)
        self.assertEqual(self.proof["capture_tool_sha256"], sha((ROOT / "tools/freeze_integration_execution_inspection.py").read_bytes()))
        self.assertEqual(self.proof["repeats"], 2)
        self.assertTrue(self.proof["complete_bound_capture_equal"])
        self.assertFalse(self.proof["candidate_outputs_used"])
        self.assertEqual(sum(path.startswith("runner/") and path.endswith(".py") for path in self.proof["source_sha256"]), 25)
        self.assertEqual(sha(self.historical_source), self.proof["source_sha256"]["tests/_execution_inspection_parity.py"])

    def test_every_opaque_byte_recipe_node_and_tree(self):
        for key in self.data["blobs"]:
            self.assertEqual(sha(self.blob(key)), key)
        for key, node in self.data["nodes"].items():
            self.assertEqual(sha(encoded(node)), key)
            self.assertFalse(PurePosixPath(node["path"]).is_absolute())
            self.assertNotIn("..", PurePosixPath(node["path"]).parts)
            if node["kind"] == "file":
                self.assertEqual("blob" in node, "runtime" not in node)
        for key, tree in self.data["trees"].items():
            self.assertEqual(sha(encoded(tree)), key)
            paths = [self.data["nodes"][node]["path"] for node in tree]
            self.assertEqual(paths[0], "")
            self.assertEqual(len(paths), len(set(paths)))
            visited = {"": "directory"}
            for node_key in tree[1:]:
                node = self.data["nodes"][node_key]
                parent = str(PurePosixPath(node["path"]).parent)
                self.assertEqual(visited["" if parent == "." else parent], "directory")
                visited[node["path"]] = node["kind"]

    def test_all_534_original_cli_identities_and_counters(self):
        original = json.loads((FIXTURES / "integration_execution_inventory.json").read_bytes())
        calls = [row for row in original["captures"][2]["repeats"][0]["calls"] if row["function"] == "Suite.check"]
        self.assertEqual(len(calls), 534)
        self.assertEqual([row["id"] for row in self.data["cases"]], [row["name"] for row in calls])
        self.assertEqual(self.proof["case_ids"], [row["id"] for row in self.data["cases"]])
        self.assertEqual(len(set(self.proof["case_ids"])), 534)
        def argument(value):
            return {"root_relative": value["relative"]} if isinstance(value, dict) else {"literal": value}
        for row, old in zip(self.data["cases"], calls, strict=True):
            self.assertEqual(row["argv"], [argument(item) for item in old["args"]])
            self.assertEqual(row["cwd"], argument(old["cwd"]))
            self.assertEqual(row["code"], old["code"])
            self.assertEqual(row["profile"], old["profile"])
            self.assertEqual(row["diagnostic"], old["diagnostic"])
            self.assertEqual(row["before"], row["after"])
            self.assertEqual(self.blob(row["stdin"]), b"")
            self.assertEqual(row["environment"], {"PATH": "", "PYTHONPATH": "", "LANG": "C.UTF-8", "COVEN_MULTIPLEXER": "",
                                                   "PYTHONDONTWRITEBYTECODE": "1", "TMPDIR": {"fixture_parent_relative": ""}})
        self.assertEqual(dict(Counter(row["category"] for row in self.data["cases"])), self.data["counts"])
        self.assertEqual(sum(self.data["counts"].values()), 534)
        self.assertEqual(sum(row["sdk"] is not None for row in self.data["cases"]), 515)
        self.assertEqual([row["id"] for row in self.data["cases"] if row["hold_lock"]], ["busy-inspect", "busy-export"])

    def test_full_cli_bytes_and_precise_root_bindings(self):
        def slots(value, path=()):
            if isinstance(value, dict):
                return [item for key, child in value.items() for item in slots(child, (*path, key))]
            if isinstance(value, list):
                return [item for index, child in enumerate(value) for item in slots(child, (*path, index))]
            return [path] if isinstance(value, str) and "${ROOT}" in value else []
        for row in self.data["cases"]:
            out, err = self.blob(row["stdout"]), self.blob(row["stderr"])
            self.assertEqual(row["python_exit"], row["code"])
            for repeat in self.proof["bindings"]:
                for name, raw in (("stdout", out), ("stderr", err)):
                    bound = raw.replace(b"${ROOT}", repeat["root"].encode())
                    reference = repeat["outputs"][row["id"] + "/" + name]
                    self.assertEqual(sha(bound), reference["sha256"])
                    self.assertEqual(len(bound), reference["bytes"])
            if "canonical" in row:
                value = json.loads(out)
                expected = json.dumps(value, ensure_ascii=False, sort_keys=True, separators=(",", ":")).encode()
                self.assertEqual(expected, self.blob(row["canonical"]))
                self.assertTrue(set(slots(value)).issubset({tuple(path) for path in row.get("diagnostic_paths", [])}))
                if not row["compact"]:
                    self.assertEqual(out, (json.dumps(value, ensure_ascii=True, indent=2) + "\n").encode("ascii"))
            elif row["code"]:
                self.assertEqual(out, b"")

    def test_dynamic_runtime_inputs_reconstruct_exact_original_bytes(self):
        nodes = [node for node in self.data["nodes"].values() if "runtime" in node]
        self.assertEqual(len(nodes), 3)
        for node in nodes:
            runtime = node["runtime"]
            template = self.blob(runtime["template"]).decode("ascii")
            for token in ("${WORKSPACE_JSON}", "${DEVICE}", "${INODE}"):
                self.assertEqual(template.count(token), 1)
            for repeat in self.proof["bindings"]:
                binding = repeat["runtime_files"][node["path"]]
                text = template.replace("${WORKSPACE_JSON}", json.dumps(binding["root"])).replace("${DEVICE}", str(binding["device"])).replace("${INODE}", str(binding["inode"]))
                raw = text.encode(runtime["encoding"])
                self.assertEqual(sha(raw), binding["sha256"])
                self.assertEqual(len(raw), binding["bytes"])
                decoder = json.JSONDecoder()
                value, end = decoder.raw_decode(text)
                self.assertEqual(value["location"], {"root": binding["root"], "device": binding["device"], "inode": binding["inode"]})
                self.assertEqual(text[end:], " " * (8 * 1024**2) if runtime["kind"] == "input" else "")

    def test_five_private_dispositions_and_eight_actual_native_guards(self):
        self.assertEqual([row["id"] for row in self.data["seams"]], self.proof["seam_ids"])
        self.assertEqual(len(self.data["seams"]), 5)
        source = self.historical_source.decode("utf-8")
        parsed = ast.parse(source)
        function = next(node for node in parsed.body if isinstance(node, ast.FunctionDef) and node.name == "parser_cases")
        branch = next(node for node in ast.walk(function) if isinstance(node, ast.If) and ast.unparse(node.test) == "not s.oracle_only")
        loop = branch.body[3]
        expression_hash = sha(ast.get_source_segment(source, loop.iter).encode())
        self.assertEqual(len(loop.iter.elts), 8)
        self.assertEqual(len(self.data["guards"]), 8)
        self.assertEqual([row["id"] for row in self.data["guards"]], self.proof["guard_ids"])
        for guard in self.data["guards"]:
            self.assertEqual(guard["source_expression_sha256"], expression_hash)
            self.assertEqual(guard["argv"][-1], {"literal": "--invalid-authoring-guard"})
            self.assertEqual(guard["before"], guard["after"])
        owner_sources = "\n".join((ROOT / path).read_text() for path in ("src/execution/inspection/tests.rs", "src/execution/source/tests.rs", "src/execution/inspection/projection/tests.rs"))
        for seam in self.data["seams"]:
            self.assertEqual(seam["before"], seam["after"])
            self.assertTrue(seam["disposition"].startswith("historical Python-only"))
            self.assertTrue(self.blob(seam["callback_source"]).strip())
            for gate in seam["native_owner_gates"]:
                self.assertIn("fn " + gate.split("::")[-1] + "(", owner_sources)
        parent = (ROOT / "tests/execution_inspection.rs").read_text()
        self.assertIn("#[cfg(unix)]", parent)
        self.assertIn("fn python_execution_inspection_cli_parity()", parent)
        self.assertIn("integration_execution_inspection::run()", parent)
        self.assertNotIn("python3", parent)
        self.assertNotIn("#[ignore]", parent)


if __name__ == "__main__":
    unittest.main()
