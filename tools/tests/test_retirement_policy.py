"""Synthetic approval and lifecycle checks; no archived code is imported/executed."""

import contextlib
import copy
import hashlib
import io
import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import retirement_coverage as coverage
import retirement_policy as policy
import retirement_consumers as consumers


class RetirementPolicyTests(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        baseline = (coverage.ROOT / coverage.MANIFEST).read_bytes()
        self.manifest = json.loads(baseline)
        self.write(coverage.MANIFEST, baseline)
        self.write("tests/proof.rs", b"#[test] fn retained() {}\n")
        ids = policy.original_ids(self.manifest)
        self.baseline = {"path": coverage.MANIFEST, "sha256": hashlib.sha256(baseline).hexdigest(),
                         "original_method_count": 941,
                         "original_ids_sha256": hashlib.sha256(("\n".join(ids) + "\n").encode()).hexdigest()}
        self.registry = {"schema_version": 1, "historical_commit": "a" * 40,
                         "coverage": {key: self.baseline[key] for key in ("path", "sha256")},
                         "original_method_count": 941, "original_ids_sha256": self.baseline["original_ids_sha256"],
                         "sources": [{"path": entry["path"], "bytes": 1, "sha256": entry["sha256"],
                                      "git": {"commit": "a" * 40, "blob": "b" * 40}, "roles": ["cutover"]}
                                     for entry in self.manifest["files"]]}
        self.registry["sources"].extend({"path": entry["path"], "bytes": 1, "sha256": entry["original_sha256"],
            "git": {"commit": "a" * 40, "blob": "c" * 40}, "roles": ["original_assertion"]}
            for entry in self.manifest["files"] if "original_sha256" in entry)
        self.review = {"schema_version": 1, "approval_status": "parent_approved", "scope": "historical_audit_cutover",
                       "user_policy_approved": True, "baseline": copy.deepcopy(self.baseline), "mapping_delta": 0,
                       "retained_native_contracts": {"cli": "retained", "data_formats": "retained", "safety": "retained"},
                       "material_blockers": []}
        self.policy = {"schema_version": 1, "mode": "historical_retirement", "baseline": self.baseline,
                       "historical_sources": {}, "review": {}, "mapping_delta": 0,
                       "contract_groups": [{"id": "legacy", "original_ids": ids,
                           "disposition": "historical_implementation", "native_contract": "retained",
                           "assertion_scope": "Retire private Python contracts, retain native CLI/formats/safety.",
                           "evidence": [self.reference("tests/proof.rs")],
                           "native_tests": ["rust::tests/proof.rs::retained"], "blockers": []}],
                       "retired_paths": [entry["path"] for entry in self.manifest["files"]],
                       "supplemental_transitions": [],
                       "release_qualifications": {"macos": "open", "msrv": "open", "installation": "open"}}
        self.inventory = consumers.build_inventory(self.root, self.policy["retired_paths"])
        self.pin()

    def write(self, name, data):
        path = self.root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)

    def reference(self, name):
        return {"path": name, "sha256": coverage.digest(self.root / name)}

    def pin(self):
        self.write(policy.REGISTRY, json.dumps(self.registry).encode())
        self.policy["historical_sources"] = self.reference(policy.REGISTRY)
        self.write("tests/retirement/consumer_inventory.json", json.dumps(self.inventory).encode())
        self.policy["consumer_inventory"] = self.reference("tests/retirement/consumer_inventory.json")
        self.review["policy_payload_sha256"] = policy.policy_payload_sha256(self.policy)
        self.write("tests/retirement/reviews/cutover.json", json.dumps(self.review).encode())
        self.policy["review"] = self.reference("tests/retirement/reviews/cutover.json")
        self.write(policy.POLICY, json.dumps(self.policy).encode())

    def load(self):
        return policy.load_policy(self.root, self.manifest, coverage.rust_tests)

    def test_approval_is_separate_from_mapping_credit_and_does_not_mutate_baseline(self):
        before = copy.deepcopy(self.manifest)
        result = self.load()
        self.assertEqual(result["blockers"], [])
        self.assertEqual(len(result["policy"]["contract_groups"][0]["original_ids"]), 941)
        self.assertEqual(self.manifest, before)
        self.assertEqual(sum(review["status"] == "mapped" for review in self.manifest["reviews"].values()), 90)

    def test_review_binds_every_semantic_policy_field_not_just_cohort_counts(self):
        original = copy.deepcopy(self.policy)
        mutations = [
            lambda value: value["contract_groups"][0].update(assertion_scope="Waive a different assertion"),
            lambda value: value["contract_groups"][0]["original_ids"].reverse(),
            lambda value: value["contract_groups"][0]["evidence"][0].update(sha256="0" * 64),
            lambda value: value["contract_groups"][0].update(native_tests=["rust::tests/proof.rs::other"]),
            lambda value: value["retired_paths"].reverse(),
            lambda value: value["supplemental_transitions"].append({"path": "tests/test_wrapper.py"}),
            lambda value: value["consumer_inventory"].update(sha256="0" * 64),
        ]
        for index, mutate in enumerate(mutations):
            self.policy = copy.deepcopy(original)
            mutate(self.policy)
            self.write(policy.POLICY, json.dumps(self.policy).encode())
            with self.subTest(index=index), self.assertRaisesRegex(ValueError, "semantic payload digest mismatch"):
                self.load()

    def test_payload_canonicalization_excludes_only_review_and_rejects_nan(self):
        expected = hashlib.sha256(json.dumps({key: value for key, value in self.policy.items() if key != "review"},
            sort_keys=True, ensure_ascii=True, allow_nan=False, separators=(",", ":")).encode()).hexdigest()
        self.assertEqual(policy.policy_payload_sha256(self.policy), expected)
        self.policy["review"] = {"arbitrary": "noncircular reference"}
        self.assertEqual(policy.policy_payload_sha256(self.policy), expected)
        self.policy["mapping_delta"] = float("nan")
        with self.assertRaises(ValueError):
            policy.policy_payload_sha256(self.policy)

    def test_same_name_native_body_replacement_cannot_keep_approval(self):
        self.write("tests/proof.rs", b"#[test] fn retained() { assert!(false); }\n")
        with self.assertRaisesRegex(ValueError, "digest mismatch"):
            self.load()
        self.policy["contract_groups"][0]["evidence"] = [self.reference("tests/proof.rs")]
        self.write(policy.POLICY, json.dumps(self.policy).encode())
        with self.assertRaisesRegex(ValueError, "semantic payload digest mismatch"):
            self.load()

    def test_native_test_file_and_complete_local_helper_closure_need_current_evidence(self):
        self.write("tests/proof.rs", b'#[path = "support/helper.rs"] mod helper;\n#[test] fn retained() {}\n')
        self.write("tests/support/helper.rs", b'include!("included.rs");\nmod nested;\n')
        self.write("tests/support/included.rs", b"fn assertion() {}\n")
        self.write("tests/support/nested.rs", b"fn assertion() {}\n")
        group = self.policy["contract_groups"][0]
        group["evidence"] = [self.reference("tests/proof.rs")]
        self.pin()
        with self.assertRaisesRegex(ValueError, "unpinned native assertion"):
            self.load()
        names = policy.assertion_sources(self.root, ["tests/proof.rs"])
        self.assertEqual(names, ["tests/proof.rs", "tests/support/helper.rs", "tests/support/included.rs", "tests/support/nested.rs"])
        group["evidence"] = [self.reference(name) for name in names]
        self.pin()
        self.assertEqual(self.load()["blockers"], [])
        group["evidence"] = [reference for reference in group["evidence"] if reference["path"] != "tests/proof.rs"]
        self.pin()
        with self.assertRaisesRegex(ValueError, "unpinned native assertion"):
            self.load()

    def test_assertion_closure_handles_manifest_include_but_not_whole_production_graph(self):
        self.write("src/production.rs", b'mod production;\n#[cfg(test)] mod tests {\n'
            b'include!(concat!(env!("CARGO_MANIFEST_DIR"), "/src/assertions.rs"));\n}\n')
        self.write("src/assertions.rs", b"#[test] fn example() {}\n")
        self.assertEqual(policy.assertion_sources(self.root, ["src/production.rs"]), ["src/assertions.rs", "src/production.rs"])

    def test_assertion_closure_resolves_plain_modules_inside_inline_test_modules(self):
        self.write("tests/proof.rs", b"mod nested { mod assertions; }\n#[test] fn retained() {}\n")
        self.write("tests/nested/assertions.rs", b"fn assert_contract() {}\n")
        self.assertEqual(policy.assertion_sources(self.root, ["tests/proof.rs"]),
                         ["tests/nested/assertions.rs", "tests/proof.rs"])

    def test_assertion_closure_cannot_follow_symlinks_escape_or_manufactured_string_modules(self):
        self.write("tests/proof.rs", b'const FAKE: &str = "mod absent;";\n#[test] fn retained() {}\n')
        self.assertEqual(policy.assertion_sources(self.root, ["tests/proof.rs"]), ["tests/proof.rs"])
        self.write("tests/proof.rs", b'#[path = "alias.rs"] mod helper;\n')
        (self.root / "tests/alias.rs").symlink_to("missing")
        with self.assertRaises(ValueError):
            policy.assertion_sources(self.root, ["tests/proof.rs"])
        self.write("tests/proof.rs", b'#[path = "../../outside.rs"] mod helper;\n')
        with self.assertRaisesRegex(ValueError, "escaping assertion"):
            policy.assertion_sources(self.root, ["tests/proof.rs"])

    def test_missing_policy_fails_closed_at_all_roots_even_without_registry(self):
        (self.root / policy.POLICY).unlink()
        with self.assertRaisesRegex(ValueError, "requires approved"):
            self.load()
        (self.root / policy.REGISTRY).unlink()
        with self.assertRaisesRegex(ValueError, "requires approved"):
            self.load()

    def test_real_root_cannot_reenter_live_mode_by_deleting_both_control_files(self):
        (self.root / policy.POLICY).unlink()
        (self.root / policy.REGISTRY).unlink()
        with mock.patch.object(policy, "__file__", str(self.root / "tools/retirement_policy.py")):
            with self.assertRaisesRegex(ValueError, "requires approved"):
                self.load()

    def test_missing_registry_is_not_a_live_mode_fallback(self):
        (self.root / policy.REGISTRY).unlink()
        with self.assertRaises(OSError):
            self.load()

    def test_missing_prior_assertion_source_version_fails_after_registry_repin(self):
        self.registry["sources"] = [entry for entry in self.registry["sources"] if "cutover" in entry["roles"]]
        self.pin()
        with self.assertRaisesRegex(ValueError, "missing historical original source version"):
            self.load()

    def test_in_memory_ledger_mutation_cannot_certify_a_different_mapping_axis(self):
        identity = next(iter(self.manifest["reviews"]))
        self.manifest["reviews"][identity]["status"] = "unresolved"
        self.assertFalse(self.load()["baseline_matches_frozen"])

    def test_rehashing_the_whole_approval_chain_cannot_rewrite_the_frozen_mapping_axis(self):
        identity = next(iter(self.manifest["reviews"]))
        self.manifest["reviews"][identity]["status"] = "unresolved"
        self.write(coverage.MANIFEST, json.dumps(self.manifest).encode())
        self.baseline["sha256"] = coverage.digest(self.root / coverage.MANIFEST)
        self.registry["coverage"]["sha256"] = self.baseline["sha256"]
        self.review["baseline"] = copy.deepcopy(self.baseline)
        self.pin()
        with self.assertRaisesRegex(ValueError, "baseline ID/count linkage mismatch"):
            self.load()

    def test_missing_pending_and_untyped_approval_fail_even_after_repin(self):
        original = copy.deepcopy(self.review)
        for key, value in [("approval_status", "pending"), ("scope", "source_transition"),
                           ("user_policy_approved", False), ("user_policy_approved", "true"),
                           ("mapping_delta", 941), ("baseline", {}), ("retained_native_contracts", {})]:
            self.review = copy.deepcopy(original)
            self.review[key] = value
            self.pin()
            with self.subTest(key=key, value=value), self.assertRaises(ValueError):
                self.load()
        (self.root / self.policy["review"]["path"]).unlink()
        with self.assertRaises(OSError):
            self.load()

    def test_unknown_omitted_and_overlapping_original_ids_fail(self):
        original = copy.deepcopy(self.policy["contract_groups"])
        for kind in ("unknown", "omitted", "overlap", "duplicate"):
            self.policy["contract_groups"] = copy.deepcopy(original)
            group = self.policy["contract_groups"][0]
            if kind == "unknown":
                group["original_ids"][0] = "python::unknown::C::test_unknown"
            elif kind == "omitted":
                group["original_ids"].pop()
            elif kind == "overlap":
                second = copy.deepcopy(group)
                second["id"] = "overlap"
                self.policy["contract_groups"].append(second)
            else:
                group["original_ids"].append(group["original_ids"][0])
            self.pin()
            with self.subTest(kind=kind), self.assertRaises(ValueError):
                self.load()

    def test_pending_groups_waivers_and_mapped_reclassification_are_rejected(self):
        original = copy.deepcopy(self.policy["contract_groups"][0])
        for key, value in [("disposition", "mapped"), ("disposition", "pending"),
                           ("native_contract", "waived"), ("assertion_scope", ""),
                           ("user_waiver", True), ("native_tests", []), ("evidence", [])]:
            self.policy["contract_groups"][0] = copy.deepcopy(original)
            self.policy["contract_groups"][0][key] = value
            self.pin()
            with self.subTest(key=key, value=value), self.assertRaises(ValueError):
                self.load()

    def test_product_blockers_remain_blockers_not_mapping_credit(self):
        self.review["material_blockers"] = ["native format gap"]
        self.policy["contract_groups"][0]["blockers"] = ["native CLI gap"]
        self.pin()
        self.assertEqual(self.load()["blockers"], ["native format gap", "native CLI gap"])

    def test_native_gap_cannot_be_hidden_by_empty_blocker_lists(self):
        self.review["known_legacy_obligations"] = [{"native_gap_found": True}]
        self.pin()
        with self.assertRaisesRegex(ValueError, "native blocker gap"):
            self.load()

    def test_pending_approval_is_inspectable_but_never_certifying(self):
        self.review["approval_status"] = "pending_parent_review"
        self.pin()
        report = coverage.audit(self.root, self.manifest, inspect_history=True)
        self.assertFalse(report["certifying"])
        self.assertFalse(report["retirement_ready"])
        with self.assertRaisesRegex(ValueError, "typed parent approval"):
            coverage.audit(self.root, self.manifest, prepare_retirement=True)

    def test_every_pin_and_native_function_is_checked(self):
        for name in (policy.REGISTRY, self.policy["review"]["path"], "tests/proof.rs", coverage.MANIFEST):
            path = self.root / name
            before = path.read_bytes()
            path.write_bytes(before + b"\n")
            with self.subTest(name=name), self.assertRaises(ValueError):
                self.load()
            path.write_bytes(before)
        self.write("tests/proof.rs", b'const FAKE: &str = "#[test] fn retained() {}";\n')
        self.policy["contract_groups"][0]["evidence"] = [self.reference("tests/proof.rs")]
        self.pin()
        with self.assertRaisesRegex(ValueError, "absent retained native test"):
            self.load()

    def test_registry_baseline_link_cannot_be_rewritten_by_repin(self):
        self.registry["coverage"]["sha256"] = "0" * 64
        self.pin()
        with self.assertRaisesRegex(ValueError, "registry baseline linkage"):
            self.load()

    def test_approved_layer_pins_current_corpora_not_dated_native_capture_sources(self):
        name = "tests/retirement/fixtures/layer.json"
        self.write(name, b"{}\n")
        layer = {"approval_status": "parent_approved", "mapping_delta": 0,
                 "fixtures": [{**self.reference(name), "bytes": 3}],
                 "source_sha256": {"src/old_capture.rs": "0" * 64},
                 "retired_helpers": [{"path": "tests/retired_helper.py"}]}
        review_name = "tests/retirement/reviews/layer.json"
        self.write(review_name, json.dumps(layer).encode())
        self.review["accepted_layer_evidence"] = [self.reference(review_name)]
        self.pin()
        self.assertEqual(self.load()["blockers"], [])
        self.write(name, b"[]\n")
        with self.assertRaisesRegex(ValueError, "digest mismatch"):
            self.load()
        self.write(name, b"{}\n")
        self.write("tests/retired_helper.py", b"pass\n")
        with self.assertRaisesRegex(ValueError, "retired path exists"):
            self.load()

    def test_retired_paths_cannot_omit_source_or_add_unrelated_path(self):
        original = list(self.policy["retired_paths"])
        for names in (original[:-1], original + ["tools/unrelated.py"], original + original[:1]):
            self.policy["retired_paths"] = names
            self.pin()
            with self.assertRaises(ValueError):
                self.load()

    def test_retired_paths_reject_files_directories_dangling_symlinks_and_ancestor_aliases(self):
        name = "tests/retired.py"
        path = self.root / name
        policy.absent_path(self.root, name)
        path.write_text("pass\n")
        with self.assertRaises(ValueError):
            policy.absent_path(self.root, name)
        path.unlink()
        path.mkdir()
        with self.assertRaises(ValueError):
            policy.absent_path(self.root, name)
        path.rmdir()
        path.symlink_to("missing")
        with self.assertRaises(ValueError):
            policy.absent_path(self.root, name)
        path.unlink()
        (self.root / "alias").symlink_to(self.root / "tests", target_is_directory=True)
        with self.assertRaises(ValueError):
            policy.absent_path(self.root, "alias/retired.py")

    def test_only_exact_typed_wrapper_transition_preserves_five_methods(self):
        entry = next(entry for entry in self.manifest["supplemental_python"] if entry["path"] == "tests/test_wrapper.py")
        change = {"path": entry["path"], "old_sha256": entry["sha256"], "new_sha256": "f" * 64,
                  "preserved_methods": [f"{cls}.{method}" for cls, names in entry["classes"].items() for method in names],
                  "retired_scope": "Python-only wrapper branch retired; native assertions retained."}
        self.policy["supplemental_transitions"] = [change]
        self.pin()
        self.assertEqual(len(self.load()["supplemental_transitions"][entry["path"]]["preserved_methods"]), 5)
        for key, value in [("old_sha256", "0" * 64), ("new_sha256", entry["sha256"]),
                           ("preserved_methods", change["preserved_methods"][:-1]), ("retired_scope", "")]:
            self.policy["supplemental_transitions"] = [{**change, key: value}]
            self.pin()
            with self.subTest(key=key), self.assertRaises(ValueError):
                self.load()

    def test_metadata_inspection_never_resolves_source_or_certifies_readiness(self):
        with mock.patch("retirement_sources.HistoricalSourceStore", side_effect=AssertionError("must not access Git")):
            report = coverage.audit(self.root, self.manifest, inspect_history=True)
            self.assertFalse(report["certifying"])
            self.assertFalse(report["retirement_ready"])
            self.assertFalse(report["source_bytes_verified"])
            with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
                self.assertEqual(coverage.main(["--root", str(self.root), "--inspect-history", "--require-retirement-ready"]), 1)

    def test_missing_or_tampered_historical_bytes_never_fall_back_to_active_sources(self):
        for message in ("historical source bytes/SHA256 mismatch", "wrong explicit Git directory"):
            with mock.patch("retirement_sources.HistoricalSourceStore", side_effect=ValueError(message)):
                with self.subTest(message=message), self.assertRaisesRegex(ValueError, message):
                    coverage.audit(self.root, self.manifest, historical_git_dir=self.root / "wrong")

    def test_raw_source_blob_tampering_is_rejected_even_when_live_source_exists(self):
        from retirement_sources import HistoricalSourceStore
        self.write(".git/HEAD", b"ref: refs/heads/synthetic\n")
        (self.root / ".git/objects").mkdir()
        (self.root / ".git/refs").mkdir()
        record = copy.deepcopy(self.registry["sources"][0])
        data = b"pass\n"
        record["bytes"] = len(data)
        registry = {**self.registry, "sources": [record]}
        self.write(record["path"], data)
        store = HistoricalSourceStore(self.root, registry=registry)

        def git(command, *args, **kwargs):
            if command == "merge-base":
                return b""
            if command == "ls-tree":
                return (f"100644 blob {'b' * 40}\t{record['path']}\0").encode()
            if command == "cat-file":
                return {"-t": b"commit\n" if args[1] == "a" * 40 else b"blob\n",
                        "-s": str(len(data)).encode(), "blob": data}[args[0]]
            raise AssertionError(f"unexpected Git read: {command}")

        with mock.patch.object(store, "_git", side_effect=git), self.assertRaisesRegex(ValueError, "bytes/SHA256 mismatch"):
            coverage.source_bytes(self.root, record["path"], store=store)


class LiveAuditModeTests(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.manifest = {"schema_version": 1, "provenance": {}, "files": [], "original_method_count": 0,
            "category_counts": dict.fromkeys(coverage.CATEGORIES, 0), "candidate_mappings": {}, "reviews": {},
            "independent_python": [], "native_integration_inventory": []}
        path = self.root / coverage.MANIFEST
        path.parent.mkdir(parents=True)
        path.write_text(json.dumps(self.manifest))

    def test_missing_controls_fail_at_alternate_root_until_explicit_live_request(self):
        with self.assertRaisesRegex(ValueError, "requires approved"):
            coverage.audit(self.root, self.manifest)
        report = coverage.audit(self.root, self.manifest, live=True)
        self.assertEqual(report["errors"], [])
        self.assertFalse(report["retirement_ready"])
        self.assertFalse(report["certifying"])

    def test_live_cli_cannot_certify_retirement(self):
        with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
            self.assertEqual(coverage.main(["--root", str(self.root), "--check"]), 1)
            self.assertEqual(coverage.main(["--root", str(self.root), "--live-audit", "--check"]), 0)
            self.assertEqual(coverage.main(["--root", str(self.root), "--live-audit", "--require-retirement-ready"]), 1)

    def test_live_request_cannot_mix_with_historical_operations(self):
        for arguments in ({"inspect_history": True}, {"prepare_retirement": True}, {"historical_git_dir": self.root}):
            with self.subTest(arguments=arguments), self.assertRaisesRegex(ValueError, "live audit cannot"):
                coverage.audit(self.root, self.manifest, live=True, **arguments)


class HistoricalLifecycleTests(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        (self.root / "tests").mkdir()
        self.name = "tests/test_sample.py"
        self.data = b"class Sample:\n    def test_original(self):\n        assert True\n"
        self.manifest = {"schema_version": 1, "provenance": {}, "files": [{"path": self.name,
            "sha256": hashlib.sha256(self.data).hexdigest(), "classes": {"Sample": ["test_original"]},
            "counts": {"A": 0, "B": 0, "C": 0, "D": 1}}], "original_method_count": 1,
            "category_counts": {"A": 0, "B": 0, "C": 0, "D": 1}, "default_obligation": "unresolved",
            "candidate_mappings": {}, "reviews": {}, "independent_python": [], "native_integration_inventory": []}
        self.context = {"registry": {"sources": [{"path": self.name, "sha256": self.manifest["files"][0]["sha256"],
                                                  "roles": ["cutover"]}]}, "policy": {"retired_paths": [self.name],
                         "release_qualifications": {"macos": "open", "msrv": "open", "installation": "open"}},
                         "blockers": [], "supplemental_transitions": {}}
        self.context["consumer_inventory"] = {"prepare_only_runner_files": []}
        self.enterContext(mock.patch.object(policy, "load_policy", return_value=self.context))
        self.store = mock.Mock()
        self.store.verify_all.return_value = self.context["registry"]["sources"]
        self.store.read.side_effect = lambda name, sha256=None: self.data
        self.store.text.side_effect = lambda name: self.data.decode()
        self.enterContext(mock.patch("retirement_sources.HistoricalSourceStore", return_value=self.store))

    def test_deleted_original_is_historical_not_current_or_mapped(self):
        report = coverage.audit(self.root, self.manifest)
        self.assertEqual(report["errors"], [])
        self.assertTrue(report["retirement_ready"])
        self.assertEqual(report["statuses"], {"unresolved": 1})
        self.assertEqual(report["full_python_method_count"], 0)
        self.assertEqual(report["historical_method_count"], 1)
        self.assertEqual(report["units"][0]["source_lifecycle"], "historical")
        self.assertNotIn(self.name, report["python_inventory"])
        self.assertIn(self.name, report["historical_python_inventory"])

    def test_prepare_requires_matching_live_bytes_and_never_grants_retired_acceptance(self):
        path = self.root / self.name
        with self.assertRaisesRegex(ValueError, "matching live"):
            coverage.audit(self.root, self.manifest, prepare_retirement=True)
        path.write_bytes(self.data)
        report = coverage.audit(self.root, self.manifest, prepare_retirement=True)
        self.assertTrue(report["preparation_verified"])
        self.assertFalse(report["retirement_ready"])
        with self.assertRaisesRegex(ValueError, "retired path exists"):
            coverage.audit(self.root, self.manifest)
        path.write_bytes(self.data.replace(b"True", b"False"))
        with self.assertRaisesRegex(ValueError, "matching live"):
            coverage.audit(self.root, self.manifest, prepare_retirement=True)

    def test_ast_assertion_tampering_remains_source_drift_even_with_identical_ids(self):
        self.data = self.data.replace(b"assert True", b"pass")
        report = coverage.audit(self.root, self.manifest)
        self.assertTrue(any("assertion source drift" in error for error in report["errors"]))
        self.assertFalse(report["retirement_ready"])

    def test_native_blocker_prevents_readiness_without_changing_status(self):
        self.context["blockers"] = ["missing native contract"]
        report = coverage.audit(self.root, self.manifest)
        self.assertFalse(report["retirement_ready"])
        self.assertEqual(report["statuses"], {"unresolved": 1})
        self.assertIn("native product blocker: missing native contract", report["errors"])

    def test_administrative_cutover_blocker_allows_preparation_only(self):
        self.context["blockers"] = ["PENDING_CONSUMER_CUTOVER: parent deletion pending"]
        path = self.root / self.name
        path.write_bytes(self.data)
        prepared = coverage.audit(self.root, self.manifest, prepare_retirement=True)
        self.assertTrue(prepared["preparation_verified"])
        self.assertFalse(prepared["retirement_ready"])
        self.assertEqual(prepared["pending_cutover_blockers"], self.context["blockers"])
        path.unlink()
        final = coverage.audit(self.root, self.manifest)
        self.assertFalse(final["retirement_ready"])
        self.assertTrue(any("retirement blocker" in error for error in final["errors"]))

    def test_current_import_closure_cannot_hide_missing_runner_sources(self):
        (self.root / "tests/helper.py").write_text("import coven\n")
        self.context["policy"]["retired_paths"].append("runner/coven.py")
        report = coverage.audit(self.root, self.manifest)
        self.assertIn("active Python consumer of retired source: tests/helper.py", report["errors"])
        self.assertFalse(report["retirement_ready"])

    def test_unauthorized_current_test_is_not_granted_historical_status(self):
        (self.root / "tests/test_unapproved.py").write_text("class Added:\n    def test_new(self): pass\n")
        report = coverage.audit(self.root, self.manifest)
        self.assertTrue(any("inventory drift" in error for error in report["errors"]))
        self.assertFalse(report["retirement_ready"])

    def test_nested_current_tests_cannot_hide_outside_frozen_supplemental_ids(self):
        (self.root / "tests/pkg").mkdir()
        (self.root / "tests/pkg/test_unapproved.py").write_text("class Added:\n    def test_new(self): pass\n")
        report = coverage.audit(self.root, self.manifest)
        self.assertTrue(any("inventory drift" in error for error in report["errors"]))
        self.assertFalse(report["retirement_ready"])


if __name__ == "__main__":
    unittest.main()
