"""Synthetic consumer declarations are never an execution or behavioral proof."""

import copy
from pathlib import Path
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import retirement_consumers as consumers
import retirement_coverage as coverage


class ConsumerInventoryTests(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.retired = ["runner/coven.py", "tests/test_coven.py"]

    def write(self, name, data):
        path = self.root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(data)

    def reviewed(self):
        inventory = consumers.build_inventory(self.root, self.retired)
        for entry in inventory["entries"]:
            entry.update(role="gate_recipe" if entry["path"] == "justfile" or entry["path"].startswith(".github/") else "development_tool",
                         reason="Synthetic current tool, reviewed at this exact source hash.")
        return inventory

    def allow_observations(self, inventory, name, role):
        entry = next(entry for entry in inventory["entries"] if entry["path"] == name)
        entry["role"] = role
        entry["allowances"] = [{**finding, "reason": "Explicit synthetic operation reviewed; not default runner execution."}
                                for finding in consumers.observations(self.root, name, self.retired)]

    def errors(self, inventory):
        return consumers.validate_inventory(self.root, inventory, self.retired)

    def test_builder_never_approves_a_file_or_dynamic_import(self):
        self.write("tools/foo.py", "import importlib\nimportlib.import_module(variable)\n")
        inventory = consumers.build_inventory(self.root, self.retired)
        self.assertEqual(inventory["entries"][0]["role"], "unreviewed")
        self.assertTrue(self.errors(inventory))
        inventory = self.reviewed()
        self.assertTrue(any("dynamic_load" in error for error in self.errors(inventory)))

    def test_scope_includes_nested_packages_scripts_tools_and_all_workflows(self):
        names = ["tools/a.py", "tools/nested/a.py", "tests/pkg/a.py", "src/a.py", "scripts/a.py",
                 "scripts/a.sh", ".github/workflows/a.yaml", "justfile", "bin/coven"]
        for name in names:
            self.write(name, "# inert source\n")
        for name in [*self.retired, "target/x.py", "tools/__pycache__/ignored.py", "tests/retirement/coverage.json"]:
            self.write(name, "# excluded\n")
        inventory = self.reviewed()
        self.assertEqual({entry["path"] for entry in inventory["entries"]}, set(names))
        self.assertEqual(self.errors(inventory), [])

    def test_new_renamed_removed_and_same_path_tampered_files_fail(self):
        self.write("tools/a.py", "pass\n")
        inventory = self.reviewed()
        self.write("tools/unknown.py", "__import__(variable)\n")
        self.assertTrue(any("file-set drift" in error for error in self.errors(inventory)))
        (self.root / "tools/unknown.py").unlink()
        self.write("tools/a.py", "assert False\n")
        self.assertTrue(any("source hash drift" in error for error in self.errors(inventory)))
        (self.root / "tools/a.py").rename(self.root / "tools/renamed.py")
        self.assertTrue(self.errors(inventory))

    def test_deleted_original_aliases_stay_known_in_scripts_and_nested_tests(self):
        for name, source in [("scripts/foo.py", "from test_coven import CovenTests\n"),
                             ("tests/pkg/foo.py", "from tests.test_coven import CovenTests\n"),
                             ("tools/foo.py", "import runner.new.namespace\n")]:
            self.write(name, source)
        inventory = self.reviewed()
        errors = self.errors(inventory)
        for name in ("scripts/foo.py", "tests/pkg/foo.py", "tools/foo.py"):
            self.assertTrue(any("retired_import" in error and name in error for error in errors))
        sources = {"tests/active.py": "from tests.test_coven import CovenTests\n"}
        inventory = coverage.python_inventory(self.root, sources, retired_paths=self.retired)
        self.assertEqual(inventory["tests/active.py"]["local_imports"], ["tests/test_coven.py"])

    def test_top_level_retired_import_cannot_be_waived_even_for_a_capture_tool(self):
        name = "tools/freeze_example.py"
        self.write(name, "import runner.coven\n")
        inventory = self.reviewed()
        self.allow_observations(inventory, name, "historical_tooling")
        self.assertTrue(any("retired_import" in error for error in self.errors(inventory)))

    def test_nested_retired_import_requires_opt_in_historical_role_and_exact_allowance(self):
        name = "tools/freeze_example.py"
        self.write(name, "def capture(verified_historical_root):\n    from runner import coven\n")
        inventory = self.reviewed()
        self.allow_observations(inventory, name, "development_tool")
        self.assertTrue(self.errors(inventory))
        self.allow_observations(inventory, name, "historical_tooling")
        self.assertEqual(self.errors(inventory), [])

    def test_historical_dynamic_import_at_module_scope_is_not_an_allowable_capture(self):
        name = "tools/freeze_example.py"
        self.write(name, "import importlib\ncapture = importlib.import_module(variable)\n")
        inventory = self.reviewed()
        self.allow_observations(inventory, name, "historical_tooling")
        self.assertTrue(self.errors(inventory))

    def test_current_installer_load_requires_explicit_current_hash_linked_allowances(self):
        name = "tests/test_installer.py"
        self.write("scripts/install.py", "pass\n")
        self.write(name, "import importlib.util\nfrom pathlib import Path\n"
                        "spec = importlib.util.spec_from_file_location('installer', Path('scripts/install.py'))\n"
                        "spec.loader.exec_module(module)\n")
        inventory = self.reviewed()
        self.assertTrue(self.errors(inventory))
        self.allow_observations(inventory, name, "native_gate")
        self.assertEqual(self.errors(inventory), [])

    def test_current_script_cannot_hide_default_binding_to_opt_in_capture(self):
        self.write("tools/freeze_example.py", "pass\n")
        self.write("scripts/current.py", "import importlib.util\n"
            "spec = importlib.util.spec_from_file_location('capture', 'tools/freeze_example.py')\n"
            "spec.loader.exec_module(module)\n")
        inventory = self.reviewed()
        self.allow_observations(inventory, "tools/freeze_example.py", "historical_tooling")
        self.allow_observations(inventory, "scripts/current.py", "development_tool")
        self.assertTrue(any("active Python binds" in error for error in self.errors(inventory)))

    def test_unrelated_safe_spec_cannot_bless_unknown_top_level_loader(self):
        self.write("scripts/current.py", "pass\n")
        self.write("tools/freeze_example.py", "import importlib.util\n"
            "safe = importlib.util.spec_from_file_location('current', 'scripts/current.py')\n"
            "unknown.loader.exec_module(module)\n")
        inventory = self.reviewed()
        self.allow_observations(inventory, "tools/freeze_example.py", "historical_tooling")
        self.assertTrue(any("top_level_dynamic_load" in error for error in self.errors(inventory)))

    def test_static_current_import_cannot_hide_default_binding_to_capture(self):
        self.write("tools/freeze_example.py", "pass\n")
        self.write("scripts/current.py", "import freeze_example\n")
        inventory = self.reviewed()
        self.allow_observations(inventory, "tools/freeze_example.py", "historical_tooling")
        self.assertTrue(any("active Python binds" in error for error in self.errors(inventory)))

    def test_actual_retired_path_loader_is_not_a_current_installer_exception(self):
        name = "tests/test_installer.py"
        self.write(name, "import importlib.util\nspec = importlib.util.spec_from_file_location('old', 'runner/coven.py')\n")
        inventory = self.reviewed()
        self.allow_observations(inventory, name, "native_gate")
        self.assertTrue(any("retired_import" in error for error in self.errors(inventory)))

    def test_inert_poison_strings_are_not_actual_imports_but_require_reviewed_scope(self):
        name = "tools/tests/test_fixture.py"
        self.write(name, 'source = "from runner import coven; raise RuntimeError()"\n')
        inventory = self.reviewed()
        self.assertTrue(self.errors(inventory))
        self.allow_observations(inventory, name, "audit_fixture")
        self.assertEqual(self.errors(inventory), [])
        self.write(name, 'from runner import coven\n')
        inventory = self.reviewed()
        self.allow_observations(inventory, name, "audit_fixture")
        self.assertTrue(self.errors(inventory))

    def test_duplicate_stale_blank_and_wildcard_allowances_fail(self):
        name = "tools/a.py"
        self.write(name, "__import__(name)\n")
        original = self.reviewed()
        self.allow_observations(original, name, "development_tool")
        for kind in ("duplicate", "stale", "blank", "wildcard"):
            inventory = copy.deepcopy(original)
            allowances = inventory["entries"][0]["allowances"]
            if kind == "duplicate":
                allowances.append(copy.deepcopy(allowances[0]))
            elif kind == "stale":
                allowances[0]["line"] += 1
            elif kind == "blank":
                allowances[0]["reason"] = ""
            else:
                allowances[0]["target"] = "*"
            with self.subTest(kind=kind):
                self.assertTrue(self.errors(inventory))

    def test_unknown_tools_cannot_be_disguised_as_historical_or_audit_fixtures(self):
        self.write("scripts/foo.py", "pass\n")
        inventory = self.reviewed()
        for role in ("historical_tooling", "audit_fixture"):
            inventory["entries"][0]["role"] = role
            self.assertTrue(self.errors(inventory))

    def test_gate_cannot_invoke_historical_or_undeclared_tool_even_with_allowance(self):
        self.write("tools/freeze_example.py", "pass\n")
        self.write("justfile", "test:\n    python3 tools/freeze_example.py\n")
        inventory = self.reviewed()
        self.allow_observations(inventory, "tools/freeze_example.py", "historical_tooling")
        self.assertTrue(any("gate references" in error for error in self.errors(inventory)))
        self.write("justfile", "test:\n    python3 scripts/missing.py\n")
        self.assertTrue(self.errors(self.reviewed()))
        self.write("justfile", "test:\n    python3 -m tools.freeze_example\n")
        inventory = self.reviewed()
        self.allow_observations(inventory, "tools/freeze_example.py", "historical_tooling")
        self.assertTrue(any("historical module" in error for error in self.errors(inventory)))

    def test_default_gate_cannot_bind_retired_command_or_unknown_recipe(self):
        self.write("justfile", "test:\n    python3 runner/coven.py\n")
        inventory = self.reviewed()
        self.allow_observations(inventory, "justfile", "gate_recipe")
        self.assertTrue(any("retired_gate_reference" in error for error in self.errors(inventory)))
        self.write("justfile", "test:\n    @just --list\n")
        self.write(".github/workflows/check.yml", "run: just unknown\n")
        self.assertTrue(any("unknown just recipe" in error for error in self.errors(self.reviewed())))
        self.write(".github/workflows/check.yml", "run: just test\n")
        self.assertEqual(self.errors(self.reviewed()), [])

    def test_test_discovery_remains_valid_but_dynamic_gate_script_is_rejected(self):
        self.write("justfile", "test:\n    python3 -m unittest discover -s tests -q\n")
        self.assertEqual(self.errors(self.reviewed()), [])
        self.write("justfile", 'test:\n    python3 "$SCRIPT"\n')
        self.assertTrue(self.errors(self.reviewed()))
        self.write("justfile", 'test:\n    python3 -I -B "$SCRIPT"\n')
        self.assertTrue(self.errors(self.reviewed()))
        self.write("justfile", 'test:\n    python3 -c "import coven"\n')
        self.assertTrue(self.errors(self.reviewed()))

    def test_recipe_dependencies_cannot_hide_unknown_or_dynamic_macros(self):
        self.write("justfile", "test: missing\n    true\n")
        self.assertTrue(any("recipe dependency" in error for error in self.errors(self.reviewed())))

    def test_dynamic_import_aliases_and_function_defaults_are_not_hidden(self):
        name = "tools/freeze_example.py"
        self.write(name, "from importlib import import_module as load\n"
                        "again = load\ndef capture(root=again(variable)): pass\n")
        inventory = self.reviewed()
        self.allow_observations(inventory, name, "historical_tooling")
        self.assertTrue(any("top_level_dynamic_load" in error for error in self.errors(inventory)))

    def test_relative_deleted_test_import_is_rejected(self):
        self.write("tests/pkg/example.py", "from .. import test_coven\n")
        self.assertTrue(any("retired_import" in error for error in self.errors(self.reviewed())))

    def test_consumer_scope_cannot_be_aliased(self):
        (self.root / "tools").mkdir()
        (self.root / "tools/alias").symlink_to("missing", target_is_directory=True)
        # A dangling link is a file to os.walk, but .py links are still rejected.
        (self.root / "tools/a.py").symlink_to("missing")
        with self.assertRaises(ValueError):
            consumers.build_inventory(self.root, self.retired)

    def test_final_requires_entire_runner_tree_absent_even_if_empty(self):
        (self.root / "runner").mkdir()
        self.assertTrue(consumers.validate_runner_tree(self.root, {}, self.retired))
        (self.root / "runner").rmdir()
        self.assertEqual(consumers.validate_runner_tree(self.root, {}, self.retired), [])
        (self.root / "runner").symlink_to("missing")
        self.assertTrue(consumers.validate_runner_tree(self.root, {}, self.retired))

    def test_prepare_allows_only_declared_sources_and_hash_reviewed_legacy_bytecode(self):
        self.write("runner/coven.py", "pass\n")
        self.write("runner/__pycache__/old.pyc", "old bytecode, never executed\n")
        inventory = self.reviewed()
        self.assertTrue(self.errors(inventory))
        inventory["prepare_only_runner_files"][0]["reason"] = "Exact pre-existing legacy bytecode; parent removes after preparation."
        self.assertEqual(self.errors(inventory), [])
        self.assertEqual(consumers.validate_runner_tree(self.root, inventory, self.retired, prepare=True), [])
        self.write("runner/new/sub.py", "pass\n")
        self.assertTrue(consumers.validate_runner_tree(self.root, inventory, self.retired, prepare=True))
        (self.root / "runner/new/sub.py").unlink()
        (self.root / "runner/new").rmdir()
        self.write("runner/__pycache__/old.pyc", "changed\n")
        self.assertTrue(any("bytecode drift" in error for error in self.errors(inventory)))

    def test_fresh_runner_data_and_symlinks_are_not_preparation_exceptions(self):
        self.write("runner/new/data.txt", "data\n")
        inventory = self.reviewed()
        self.assertTrue(self.errors(inventory))
        self.assertTrue(consumers.validate_runner_tree(self.root, {"prepare_only_runner_files": []}, self.retired, prepare=True))
        (self.root / "runner/new/link").symlink_to("missing")
        with self.assertRaises(ValueError):
            consumers.build_inventory(self.root, self.retired)


if __name__ == "__main__":
    unittest.main()
