"""Historical capture evidence and CURRENT native wiring, not a runtime gate."""

import hashlib
import importlib.util
import json
from pathlib import Path
import re
import unittest


ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location("integration_execution_freezer", ROOT / "tools/freeze_integration_execution.py")
FREEZER = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(FREEZER)


class InventoryChecks(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.inventory = json.loads((ROOT / FREEZER.DEST).read_bytes())
        cls.status = json.loads((ROOT / "tests/retirement/fixtures/integration_execution_remaining.json").read_bytes())

    def test_pinned_historical_only_provenance(self):
        value = self.inventory
        self.assertEqual(value["historical_commit"], FREEZER.PIN)
        self.assertIs(value["native_retirement_credit"], False)
        self.assertEqual(value["capture_tool_sha256"], FREEZER.sha((ROOT / "tools/freeze_integration_execution.py").read_bytes()))
        pins = value["source_sha256"]
        self.assertEqual(sum(path.startswith("runner/") and path.endswith(".py") for path in pins), 25)
        for driver in FREEZER.DRIVERS:
            self.assertIn("tests/" + driver, pins)
        self.assertTrue(all(len(digest) == 64 and all(char in "0123456789abcdef" for char in digest) for digest in pins.values()))

    def test_full_observed_counts_and_repeat_identities(self):
        captures = self.inventory["captures"]
        self.assertEqual([item["driver"] for item in captures], list(FREEZER.DRIVERS))
        # These are the observed historical summaries, not native coverage claims.
        counts = [(120, 120), (175, 175), (539, 539), (213, 229), (127, 140)]
        for item, (calls, activities) in zip(captures, counts, strict=True):
            with self.subTest(driver=item["driver"]):
                self.assertEqual(len(item["repeats"]), 2)
                first, second = item["repeats"]
                self.assertEqual(FREEZER.control_flow(first), FREEZER.control_flow(second))
                self.assertEqual(item["control_flow_sha256"], hashlib.sha256(FREEZER.encoded(FREEZER.control_flow(first))).hexdigest())
                for repeat in item["repeats"]:
                    self.assertEqual(len(repeat["calls"]), calls)
                    self.assertEqual([row["ordinal"] for row in repeat["calls"]], list(range(1, calls + 1)))
                    self.assertTrue(all(row["returned"] for row in repeat["calls"]))
                    summary = repeat["summary"]
                    self.assertEqual(summary.get("total", summary.get("cases")), activities)
                    self.assertFalse(summary.get("failures"))
                    self.assertIs(summary["oracle_only"], True)
                    if "categories" in summary:
                        self.assertEqual(sum(summary["categories"].values()), activities)

    def test_control_flow_retains_case_and_route_identity(self):
        first = self.inventory["captures"][0]["repeats"][0]
        changed = json.loads(json.dumps(first))
        changed["calls"][0]["workspace"]["relative"] = "different-case"
        self.assertNotEqual(FREEZER.control_flow(first), FREEZER.control_flow(changed))
        changed = json.loads(json.dumps(first))
        changed["calls"][0]["workspace"]["temporary_root"] = "different-disposable-location"
        self.assertEqual(FREEZER.control_flow(first), FREEZER.control_flow(changed))
        inspection = self.inventory["captures"][2]["repeats"][0]
        changed = json.loads(json.dumps(inspection))
        row = next(row for row in changed["calls"] if "args" in row)
        row["args"][0] = "different-route"
        self.assertNotEqual(FREEZER.control_flow(inspection), FREEZER.control_flow(changed))

    def assert_native_entry(self, source, name, call, ignored=False):
        # Scope attributes to this function. An ignored self-exec contender is
        # not an ignored public parent and must not invalidate its native gate.
        match = re.search(r"(?P<attributes>(?:^#\[[^\n]+\]\n)+)^fn " + re.escape(name)
                          + r"\(\)\s*\{(?P<body>.*?)^\}", source, re.MULTILINE | re.DOTALL)
        self.assertIsNotNone(match, name)
        attributes, body = match.group("attributes", "body")
        self.assertIn("#[test]", attributes)
        self.assertIn("#[cfg(unix)]", attributes)
        self.assertEqual(bool(re.search(r"#\[\s*ignore\b", attributes)), ignored, name)
        compact = lambda text: re.sub(r"\s+", "", text).replace(",)", ")")
        self.assertEqual(compact(body), compact(call + ";"), name)

    def test_current_native_public_parents_and_contender_auxiliaries(self):
        parents = self.status["current_native"]["parents"]
        expected_names = ["python_execution_authority_history_and_refusal_parity",
                          "python_execution_v2_authority_history_and_refusal_parity",
                          "python_execution_inspection_cli_parity",
                          "python_execution_maintenance_cli_parity",
                          "temporary_python_execution_lifecycle_cli_parity"]
        self.assertEqual([parent["parent_test"] for parent in parents], expected_names)
        auxiliary_names = []
        for parent in parents:
            with self.subTest(parent=parent["parent_test"]):
                source = (ROOT / parent["rust_parent"]).read_text()
                helper = (ROOT / parent["support_file"]).read_text()
                self.assert_native_entry(source, parent["parent_test"], parent["native_call"])
                self.assertIn('#[path = "' + parent["support_file"].removeprefix("tests/") + '"]', source)
                self.assertIn("mod " + parent["module"] + ";", source)
                self.assertRegex(helper, r"\bpub fn " + re.escape(parent["native_entry"]) + r"\(")
                self.assertNotIn("python3", source)
                self.assertNotIn(parent["driver"], source)
                names = {parent["parent_test"]}
                for auxiliary in parent["ignored_contender_auxiliaries"]:
                    name = auxiliary["test"]
                    names.add(name)
                    auxiliary_names.append(name)
                    self.assert_native_entry(source, name, auxiliary["native_call"], ignored=True)
                    self.assertRegex(helper, r"\bpub fn " + re.escape(auxiliary["native_entry"]) + r"\(")
                    # Resolving the executable into a local first is equivalent
                    # to an inline constructor; this is a wiring check, not a
                    # whitespace-sensitive Rust implementation snapshot.
                    self.assertIn("std::env::current_exe()", helper)
                    self.assertIn("Command::new(", helper)
                    launches = re.findall(r"\.args\(\[(.*?)\]\)", helper, re.DOTALL)
                    self.assertTrue(any(all('"' + arg + '"' in argv for arg in (name, "--ignored", "--exact"))
                                        for argv in launches), "parent-launched native contender: " + name)
                self.assertEqual(set(re.findall(r"^fn (\w+)\(\)", source, re.MULTILINE)), names)
        self.assertEqual(auxiliary_names, ["maintenance_independent_os_contender", "lifecycle_independent_lock_probe"])

    def test_ignored_public_parent_is_rejected_even_with_valid_auxiliaries(self):
        for parent in self.status["current_native"]["parents"]:
            source = (ROOT / parent["rust_parent"]).read_text()
            ignored = source.replace("fn " + parent["parent_test"] + "()", "#[ignore]\nfn " + parent["parent_test"] + "()")
            with self.subTest(parent=parent["parent_test"]), self.assertRaises(AssertionError):
                self.assert_native_entry(ignored, parent["parent_test"], parent["native_call"])

    def test_remaining_inventory_is_bound_and_explicit(self):
        remaining = self.status
        self.assertEqual(remaining["schema_version"], 2)
        self.assertEqual(remaining["inventory_sha256"], FREEZER.sha((ROOT / FREEZER.DEST).read_bytes()))
        self.assertEqual(remaining["historical_commit"], FREEZER.PIN)
        self.assertIs(remaining["native_retirement_credit"], False)
        historical = remaining["historical_before"]
        self.assertEqual(historical["native_parent_drivers_converted"], 0)
        self.assertIs(historical["all_original_python_gates_active"], True)
        before = historical["unconverted_at_capture"]
        self.assertEqual([item["driver"] for item in before], list(FREEZER.DRIVERS))
        self.assertEqual(len(before[2]["native_only_uncaptured_branch"]["routes"]), 8)
        self.assertEqual(len(before[3]["race_scenarios"]), 6)
        self.assertEqual(len(before[4]["race_scenarios"]), 6)
        current = remaining["current_native"]
        self.assertEqual(current["native_parent_drivers_converted"], 5)
        self.assertIs(current["all_retained_public_parents_native"], True)
        self.assertEqual(current["remaining_parent_driver_conversions"], [])
        self.assertEqual([item["driver"] for item in current["parents"]], list(FREEZER.DRIVERS))
        self.assertEqual([item["parent_test"] for item in current["parents"]], [item["parent_test"] for item in before])


if __name__ == "__main__":
    unittest.main()
