"""Focused capture checks, not a replacement for any Rust acceptance gate.

Run with Python -I -B and INTEGRATION_OBSERVATION_HISTORICAL_ROOT pointing to the
explicit external archive. The caller supplies an owned, disk-backed TMPDIR.
"""
import importlib.util
import json
import os
from pathlib import Path
import shutil
import tempfile
import unittest

PROJECT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location(
    "integration_capture", PROJECT / "tools/freeze_integration_observation.py")
CAPTURE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(CAPTURE)


class CaptureChecks(unittest.TestCase):
    def setUp(self):
        self.original = Path(os.environ["INTEGRATION_OBSERVATION_HISTORICAL_ROOT"])
        self.temporary = tempfile.TemporaryDirectory(dir=os.environ["TMPDIR"])
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name) / "archive"
        shutil.copytree(self.original, self.root)
        # The reference archive is read-only; only these owned adversarial copies
        # are made writable. Never chmod or edit the original constructors.
        for path in [self.root, *self.root.rglob("*")]:
            path.chmod(path.stat().st_mode | 0o200)

    def test_pinned_inputs_and_originals(self):
        pins = CAPTURE.verify(PROJECT, self.root)
        self.assertEqual(len(pins), 36)
        for name in CAPTURE.INPUTS[3:6]:
            self.assertEqual(CAPTURE.digest((PROJECT / name).read_bytes()), pins[name])

    def test_changed_inputs_refused(self):
        for name in ("runner/coven.py", *CAPTURE.INPUTS):
            with self.subTest(name=name):
                path = self.root / name
                raw = path.read_bytes()
                try:
                    path.write_bytes(raw + b"\n")
                    with self.assertRaisesRegex(ValueError, "historical input differs"):
                        CAPTURE.verify(PROJECT, self.root)
                finally:
                    path.write_bytes(raw)

    def test_bytecode_refused(self):
        (self.root / "runner/stale.pyc").write_bytes(b"untrusted")
        with self.assertRaisesRegex(ValueError, "bytecode"):
            CAPTURE.verify(PROJECT, self.root)

    def test_extra_runner_refused(self):
        (self.root / "runner/unpinned.py").write_bytes(b"raise RuntimeError")
        with self.assertRaisesRegex(ValueError, "unexpected or missing"):
            CAPTURE.verify(PROJECT, self.root)

    def test_input_symlink_refused(self):
        path = self.root / CAPTURE.INPUTS[3]
        path.unlink()
        path.symlink_to(self.original / CAPTURE.INPUTS[3])
        with self.assertRaisesRegex(ValueError, "symlink"):
            CAPTURE.verify(PROJECT, self.root)

    def test_checkout_refused(self):
        with self.assertRaisesRegex(ValueError, "outside checkout"):
            CAPTURE.verify(PROJECT, PROJECT)
        (self.root / ".git").write_text("gitdir: forbidden")
        with self.assertRaisesRegex(ValueError, "git archive"):
            CAPTURE.verify(PROJECT, self.root)

    def test_checked_in_template_hashes_and_counts(self):
        fixtures = PROJECT / "tests/retirement/fixtures"
        raw = (fixtures / "integration_observation_templates.json").read_bytes()
        corpus = json.loads(raw)
        proof = json.loads((fixtures / "integration_observation_templates_provenance.json").read_bytes())
        self.assertEqual(CAPTURE.digest(raw), proof["corpus_sha256"])
        self.assertEqual(CAPTURE.digest((PROJECT / "tools/freeze_integration_observation.py").read_bytes()),
                         proof["capture_tool_sha256"])
        self.assertEqual([r["id"] for r in corpus["templates"]], list(CAPTURE.IDS))
        self.assertEqual(proof["source_sha256"], CAPTURE.verify(PROJECT, self.root))
        self.assertEqual(corpus["acceptance_scenario_count"], 0)
        self.assertEqual(proof["acceptance_scenario_count"], 0)
        for row in corpus["templates"]:
            self.assertEqual(CAPTURE.digest(row["template_utf8"].encode()), row["template_sha256"])


if __name__ == "__main__":
    unittest.main()
