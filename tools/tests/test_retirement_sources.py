"""Focused source-provider checks; archived Python is always inert data."""

import ast
from collections import Counter
import copy
import ctypes
import hashlib
import json
import os
from pathlib import Path
import signal
import subprocess
import sys
import tempfile
import time
import unittest
from unittest import mock

from tools import retirement_sources as sources


ROOT = Path(__file__).resolve().parents[2]


def sha(data):
    return hashlib.sha256(data).hexdigest()


class SourceStoreTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory(prefix="source-fixture-", dir=os.environ["TMPDIR"])
        self.addCleanup(self.directory.cleanup)
        self.root = Path(self.directory.name)
        self.env = {"PATH": os.environ["PATH"], "TMPDIR": os.environ["TMPDIR"],
                    "GIT_CONFIG_GLOBAL": "/dev/null", "GIT_CONFIG_NOSYSTEM": "1",
                    "GIT_AUTHOR_NAME": "Source Fixture", "GIT_AUTHOR_EMAIL": "fixture@example.invalid",
                    "GIT_COMMITTER_NAME": "Source Fixture", "GIT_COMMITTER_EMAIL": "fixture@example.invalid"}
        self.git("init", "--quiet", "--template=", "--initial-branch=main")
        (self.root / ".git/info").mkdir(exist_ok=True)
        self.path = "runner/poison.py"
        (self.root / "runner").mkdir()
        self.old = b"raise RuntimeError('historical source must never execute')\n"
        self.new = f"from pathlib import Path\nPath({str(self.root / 'EXECUTED')!r}).touch()\nraise SystemExit(99)\n".encode()
        (self.root / self.path).write_bytes(self.old)
        self.git("add", "--", self.path)
        self.git("-c", "core.hooksPath=/dev/null", "commit", "--quiet", "-m", "old data")
        self.old_commit = self.git("rev-parse", "HEAD").decode().strip()
        old_record = self.record(self.old, self.old_commit, ["oracle_previous"])
        (self.root / self.path).write_bytes(self.new)
        self.git("add", "--", self.path)
        self.git("-c", "core.hooksPath=/dev/null", "commit", "--quiet", "-m", "cutover data")
        self.commit = self.git("rev-parse", "HEAD").decode().strip()
        self.registry = {
            "schema_version": 1, "historical_commit": self.commit,
            "coverage": {"path": "coverage.json", "sha256": "0" * 64},
            "original_method_count": 0, "original_ids_sha256": sha(b""),
            "sources": [old_record, self.record(self.new, self.commit, ["cutover"])],
        }

    def git(self, *args, input=None):
        return subprocess.run(["git", *args], cwd=self.root, env=self.env, input=input,
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                              timeout=10, check=True).stdout

    def record(self, data, commit, roles):
        return {"path": self.path, "bytes": len(data), "sha256": sha(data),
                "git": {"commit": commit,
                        "blob": self.git("rev-parse", f"{commit}:{self.path}").decode().strip()},
                "roles": roles}

    def store(self, registry=None, **kwargs):
        return sources.HistoricalSourceStore(self.root, self.registry if registry is None else registry, **kwargs)

    def test_default_and_explicit_versions_are_data_and_survive_deleted_worktree(self):
        (self.root / self.path).unlink()
        store = self.store()
        self.assertEqual(store.read(self.path), self.new)
        self.assertEqual(store.text(self.path, sha(self.old)), self.old.decode())
        self.assertFalse((self.root / "EXECUTED").exists())
        self.assertEqual(store.verify_all(), self.registry["sources"])
        self.assertEqual(self.git("show", f"{self.old_commit}:{self.path}"), store.read(self.path, sha(self.old)))

    def test_active_source_alias_is_not_consulted(self):
        (self.root / self.path).unlink()
        (self.root / self.path).symlink_to("/does/not/exist")
        self.assertEqual(self.store().read(self.path), self.new)

    def test_verified_blobs_are_cached_per_instance(self):
        store = self.store()
        self.assertEqual(store.read(self.path), self.new)
        with mock.patch.object(store, "_git", side_effect=AssertionError("cache miss")):
            self.assertEqual(store.text(self.path), self.new.decode())
        self.assertFalse(self.store()._blobs)

    def test_registry_is_copied_and_report_is_copied(self):
        store = self.store()
        self.registry["sources"].clear()
        report = store.verify_all()
        report.clear()
        self.assertEqual(store.read(self.path), self.new)

    def test_unknown_version_and_missing_cutover_have_no_fallback(self):
        with self.assertRaises(ValueError):
            self.store().read(self.path, "0" * 64)
        self.registry["sources"].pop()
        with self.assertRaises(ValueError):
            self.store().read(self.path)
        with self.assertRaises(ValueError):
            self.store().read("runner/missing.py")

    def test_wrong_explicit_git_directory_never_uses_project_git(self):
        for directory in (self.root / "missing", self.root / "runner"):
            with self.subTest(directory=directory), self.assertRaises(ValueError):
                self.store(git_dir=directory).read(self.path)

    def test_commit_path_must_map_exact_blob(self):
        self.registry["sources"][1]["git"]["commit"] = self.old_commit
        with self.assertRaisesRegex(ValueError, "commit/path/blob"):
            self.store().read(self.path)

    def test_wrong_blob_and_non_blob_locator_fail(self):
        for blob in (self.registry["sources"][0]["git"]["blob"], self.commit, "0" * 40):
            with self.subTest(blob=blob):
                self.registry["sources"][1]["git"]["blob"] = blob
                with self.assertRaises(ValueError):
                    self.store().read(self.path)

    def test_wrong_hash_and_length_fail(self):
        for field, value in (("sha256", "0" * 64), ("bytes", len(self.new) + 1)):
            registry = copy.deepcopy(self.registry)
            registry["sources"][1][field] = value
            with self.subTest(field=field), self.assertRaises(ValueError):
                self.store(registry).read(self.path)

    def test_deleted_object_and_git_failure_are_provider_errors(self):
        blob = self.registry["sources"][1]["git"]["blob"]
        (self.root / ".git/objects" / blob[:2] / blob[2:]).unlink()
        with self.assertRaises(ValueError):
            self.store().read(self.path)
        with mock.patch.object(sources.subprocess, "Popen", side_effect=OSError("unavailable")):
            with self.assertRaisesRegex(ValueError, "unavailable"):
                self.store().read(self.path)

    def test_dangling_commit_is_not_a_historical_locator(self):
        tree = self.git("rev-parse", "HEAD^{tree}").decode().strip()
        dangling = self.git("commit-tree", tree, input=b"unreachable\n").decode().strip()
        self.registry["sources"][1]["git"]["commit"] = dangling
        with self.assertRaisesRegex(ValueError, "unreachable"):
            self.store().read(self.path)

    def test_symlink_git_mode_is_not_source(self):
        (self.root / self.path).unlink()
        (self.root / self.path).symlink_to("elsewhere.py")
        self.git("add", "--", self.path)
        self.git("-c", "core.hooksPath=/dev/null", "commit", "--quiet", "-m", "symlink")
        commit = self.git("rev-parse", "HEAD").decode().strip()
        self.registry["historical_commit"] = commit
        self.registry["sources"][1] = self.record(b"elsewhere.py", commit, ["cutover"])
        with self.assertRaisesRegex(ValueError, "regular mode"):
            self.store().read(self.path)

    def test_git_replacements_are_disabled(self):
        old_blob = self.registry["sources"][0]["git"]["blob"]
        new_blob = self.registry["sources"][1]["git"]["blob"]
        self.git("replace", old_blob, new_blob)
        self.git("replace", self.old_commit, self.commit)
        self.assertEqual(self.store().read(self.path, sha(self.old)), self.old)

    def test_git_environment_is_scrubbed_and_lazy_fetch_is_disabled(self):
        store = self.store()
        popen = sources.subprocess.Popen
        with mock.patch.dict(os.environ, {"GIT_DIR": "/bad", "GIT_OBJECT_DIRECTORY": "/bad",
                                          "GIT_CONFIG_COUNT": "1", "GIT_CONFIG_KEY_0": "alias.cat-file",
                                          "GIT_CONFIG_VALUE_0": "!false", "GIT_CONFIG_GLOBAL": "/bad"}):
            with mock.patch.object(sources.subprocess, "Popen", wraps=popen) as calls:
                self.assertEqual(store.read(self.path), self.new)
        for call in calls.call_args_list:
            command = call.args[0]
            env = call.kwargs["env"]
            self.assertIn("--no-replace-objects", command)
            self.assertIn("core.hooksPath=/dev/null", command)
            self.assertEqual(env["GIT_NO_LAZY_FETCH"], "1")
            self.assertEqual(env["GIT_CONFIG_GLOBAL"], "/dev/null")
            self.assertEqual(env["GIT_CONFIG_NOSYSTEM"], "1")
            self.assertNotIn("GIT_CONFIG_COUNT", env)
            self.assertNotIn("GIT_OBJECT_DIRECTORY", env)
            self.assertNotIn("shell", call.kwargs)

    def test_missing_promisor_blob_never_starts_remote_helper(self):
        marker = self.root / "REMOTE_CONTACTED"
        helper = self.root / "git-remote-tripwire"
        helper.write_text(f"#!/bin/sh\n: > '{marker}'\nexit 1\n")
        helper.chmod(0o755)
        self.git("config", "remote.origin.url", "tripwire::fixture")
        self.git("config", "remote.origin.promisor", "true")
        self.git("config", "extensions.partialClone", "origin")
        self.git("config", "protocol.tripwire.allow", "always")
        blob = self.registry["sources"][1]["git"]["blob"]
        (self.root / ".git/objects" / blob[:2] / blob[2:]).unlink()
        with mock.patch.dict(os.environ, {"PATH": f"{self.root}:{os.environ['PATH']}"}):
            with self.assertRaises(ValueError):
                self.store().read(self.path)
        self.assertFalse(marker.exists(), "provider attempted a lazy fetch")

    def test_reported_oversized_blob_is_rejected_before_loading_bytes(self):
        store = self.store()
        original = store._git

        def oversized(*args, **kwargs):
            if args[:2] == ("cat-file", "-s"):
                return str(sources.MAX_BYTES + 1).encode() + b"\n"
            if args[:2] == ("cat-file", "blob"):
                self.fail("oversized blob was loaded")
            return original(*args, **kwargs)

        with mock.patch.object(store, "_git", side_effect=oversized):
            with self.assertRaisesRegex(ValueError, "length mismatch"):
                store.read(self.path)

    def test_invalid_paths_are_rejected_before_git(self):
        invalid = ("", "/runner/x.py", "../x.py", "runner/../x.py", "./runner/x.py",
                   "runner//x.py", "runner/./x.py", "runner/x.py/", "runner/x\n.py",
                   "runner/x\r.py", "runner/x\x00.py", "runner\\x.py", True, None)
        for path in invalid:
            with self.subTest(path=path):
                registry = copy.deepcopy(self.registry)
                registry["sources"][0]["path"] = path
                with self.assertRaises(ValueError):
                    self.store(registry)
                with mock.patch.object(sources.subprocess, "Popen", side_effect=AssertionError("unsafe Git call")):
                    with self.assertRaises(ValueError):
                        self.store().read(path)

    def test_literal_git_pathspec_does_not_expand_source_path(self):
        registry = copy.deepcopy(self.registry)
        registry["sources"][1]["path"] = "runner/*.py"
        with self.assertRaisesRegex(ValueError, "commit/path/blob"):
            self.store(registry).read("runner/*.py")

    def test_invalid_sizes_boolean_integer_and_huge_numbers(self):
        for value in (-1, True, False, 1.0, "1", sources.MAX_BYTES + 1, 10 ** 1000):
            registry = copy.deepcopy(self.registry)
            registry["sources"][0]["bytes"] = value
            with self.subTest(value=str(value)[:30]), self.assertRaises(ValueError):
                self.store(registry)
        for field in ("schema_version", "original_method_count"):
            registry = copy.deepcopy(self.registry)
            registry[field] = True
            with self.assertRaises(ValueError):
                self.store(registry)

    def test_duplicate_versions_ambiguous_cutover_and_bad_roles(self):
        registry = copy.deepcopy(self.registry)
        registry["sources"].append(copy.deepcopy(registry["sources"][0]))
        with self.assertRaisesRegex(ValueError, "duplicate source"):
            self.store(registry)
        registry = copy.deepcopy(self.registry)
        registry["sources"][0]["roles"] = ["cutover"]
        with self.assertRaisesRegex(ValueError, "ambiguous cutover"):
            self.store(registry)
        for roles in ([], ["approved"], ["cutover", "cutover"], [True], "cutover"):
            registry = copy.deepcopy(self.registry)
            registry["sources"][0]["roles"] = roles
            with self.subTest(roles=roles), self.assertRaises(ValueError):
                self.store(registry)

    def test_schema_hashes_and_locators_are_strict(self):
        for value in (True, None, "HEAD", "a" * 39, "A" * 40, "0" * 41):
            registry = copy.deepcopy(self.registry)
            registry["sources"][0]["git"]["commit"] = value
            with self.subTest(value=value), self.assertRaises(ValueError):
                self.store(registry)
        with self.assertRaises(ValueError):
            self.store({})
        with self.assertRaises(ValueError):
            self.store().read(self.path, "HEAD")

    def test_decode_only_after_byte_verification(self):
        (self.root / self.path).write_bytes(b"\xff")
        self.git("add", "--", self.path)
        self.git("-c", "core.hooksPath=/dev/null", "commit", "--quiet", "-m", "binary")
        commit = self.git("rev-parse", "HEAD").decode().strip()
        self.registry["historical_commit"] = commit
        self.registry["sources"][1] = self.record(b"\xff", commit, ["cutover"])
        self.assertEqual(self.store().read(self.path), b"\xff")
        with self.assertRaises(UnicodeDecodeError):
            self.store().text(self.path)
        self.registry["sources"][1]["sha256"] = "0" * 64
        with self.assertRaisesRegex(ValueError, "SHA256 mismatch"):
            self.store().text(self.path)

    def test_load_registry_and_reject_duplicate_keys_and_aliases(self):
        registry_path = self.root / sources.REGISTRY
        registry_path.parent.mkdir(parents=True)
        registry_path.write_text(json.dumps(self.registry))
        self.assertEqual(sources.load_registry(self.root), self.registry)
        self.assertEqual(sources.HistoricalSourceStore(self.root).read(self.path), self.new)
        with mock.patch.object(sources, "MAX_BYTES", 1):
            with self.assertRaisesRegex(ValueError, "size limit"):
                sources.load_registry(self.root)
        registry_path.write_text('{"schema_version":1,"schema_version":1}')
        with self.assertRaisesRegex(ValueError, "duplicate JSON"):
            sources.load_registry(self.root)
        registry_path.unlink()
        registry_path.symlink_to(self.root / self.path)
        with self.assertRaisesRegex(ValueError, "aliased"):
            sources.load_registry(self.root)
        with self.assertRaises(ValueError):
            sources.load_registry(self.root, "../outside.json")
        (self.root / "alias").symlink_to("tests", target_is_directory=True)
        with self.assertRaisesRegex(ValueError, "aliased"):
            sources.load_registry(self.root, "alias/retirement/historical_sources.json")

    def test_mutating_exposed_metadata_after_both_versions_cached_cannot_change_reads(self):
        store = self.store()
        expected = copy.deepcopy(self.registry)
        store.verify_all()
        for record in store.registry["sources"]:
            record["roles"][:] = ["cutover"]
            record["git"]["blob"] = expected["sources"][0]["git"]["blob"]
            record["git"]["commit"] = self.old_commit
            record["sha256"] = sha(self.new)
            record["bytes"] = len(self.old)
        report = store.verify_all()
        report[1]["git"]["blob"] = expected["sources"][0]["git"]["blob"]
        report[1]["roles"].clear()
        self.assertEqual(store.registry, expected)
        self.assertEqual(store.read(self.path), self.new)
        self.assertEqual(store.read(self.path, sha(self.old)), self.old)
        self.assertEqual(store.read(self.path, sha(self.new)), self.new)
        self.assertEqual(store.verify_all(), expected["sources"])
        with self.assertRaises(AttributeError):
            store.registry = expected

    def test_registry_fifo_and_directory_fail_without_blocking(self):
        fifo = self.root / "registry-fifo"
        os.mkfifo(fifo)
        for name in ("registry-fifo", "runner"):
            with self.subTest(name=name), self.assertRaisesRegex(ValueError, "regular file"):
                sources.load_registry(self.root, name)

    def test_registry_growth_and_type_race_are_rejected(self):
        path = self.root / "registry.json"
        path.write_bytes(b"{}")
        read = sources.os.read
        grew = False

        def growing(fd, size):
            nonlocal grew
            if not grew:
                grew = True
                path.write_bytes(b"x" * 129)
            return read(fd, size)

        with mock.patch.object(sources, "MAX_BYTES", 128):
            with mock.patch.object(sources.os, "read", side_effect=growing):
                with self.assertRaisesRegex(ValueError, "size limit"):
                    sources.load_registry(self.root, "registry.json")
        path.unlink()
        path.write_bytes(b"{}")
        open_file = sources.os.open

        def swapped(name, flags, **kwargs):
            if name == "registry.json":
                path.unlink()
                os.mkfifo(path)
            return open_file(name, flags, **kwargs)

        with mock.patch.object(sources.os, "open", side_effect=swapped):
            with self.assertRaisesRegex(ValueError, "regular file"):
                sources.load_registry(self.root, "registry.json")

    def test_git_directory_and_ancestor_aliases_are_rejected(self):
        alias = self.root / "git-alias"
        alias.symlink_to(".git", target_is_directory=True)
        with self.assertRaisesRegex(ValueError, "aliased"):
            self.store(git_dir=alias)
        ancestor = self.root / "ancestor-alias"
        ancestor.symlink_to(self.root, target_is_directory=True)
        with self.assertRaisesRegex(ValueError, "aliased"):
            self.store(git_dir=ancestor / ".git")
        with self.assertRaisesRegex(ValueError, "aliased"):
            sources.HistoricalSourceStore(ancestor, self.registry)
        pointer = self.root / "git-file"
        pointer.write_text(f"gitdir: {self.root / '.git'}\n")
        with self.assertRaises(ValueError):
            self.store(git_dir=pointer)

    def test_git_redirections_and_critical_directory_aliases_are_rejected(self):
        git_dir = self.root / ".git"
        for name in ("objects/info/alternates", "objects/info/http-alternates", "commondir", "gitdir", "info/grafts"):
            member = git_dir / name
            member.write_text(str(self.root / "external-objects") + "\n")
            try:
                with self.subTest(name=name), self.assertRaisesRegex(ValueError, "redirection"):
                    self.store()
            finally:
                member.unlink()
        for name in ("objects", "objects/info", "objects/pack", "refs"):
            member = git_dir / name
            moved = member.with_name(member.name + "-real")
            member.rename(moved)
            member.symlink_to(moved, target_is_directory=True)
            try:
                with self.subTest(name=name), self.assertRaisesRegex(ValueError, "aliased"):
                    self.store()
            finally:
                member.unlink()
                moved.rename(member)

    def test_loose_object_and_pack_member_aliases_fail_before_git(self):
        store = self.store()
        for name in ("HEAD", "config", "objects/pack/pack-hostile.pack", "refs/heads/main"):
            member = self.root / ".git" / name
            original = member.read_bytes() if member.exists() else None
            if original is not None:
                member.unlink()
            member.symlink_to(self.root / "not-local")
            try:
                with self.subTest(name=name), mock.patch.object(sources.subprocess, "Popen") as popen:
                    with self.assertRaisesRegex(ValueError, "aliased"):
                        store.read(self.path)
                    popen.assert_not_called()
            finally:
                member.unlink()
                if original is not None:
                    member.write_bytes(original)
        blob = self.registry["sources"][1]["git"]["blob"]
        member = self.root / ".git/objects" / blob[:2] / blob[2:]
        member.unlink()
        member.symlink_to(self.root / "not-local")
        with mock.patch.object(sources.subprocess, "Popen") as popen:
            with self.assertRaisesRegex(ValueError, "aliased"):
                store._git("cat-file", "blob", blob, limit=len(self.new))
            popen.assert_not_called()

    def test_implicit_tree_object_alias_and_fanout_alias_are_rejected(self):
        tree = self.git("rev-parse", "HEAD^{tree}").decode().strip()
        member = self.root / ".git/objects" / tree[:2] / tree[2:]
        original = member.read_bytes()
        store = self.store()
        member.unlink()
        member.symlink_to(self.root / "outside-tree")
        with mock.patch.object(sources.subprocess, "Popen") as popen:
            with self.assertRaisesRegex(ValueError, "aliased"):
                store.read(self.path)
            popen.assert_not_called()
        member.unlink()
        member.write_bytes(original)
        fanout = member.parent
        moved = fanout.with_name(fanout.name + "-real")
        fanout.rename(moved)
        fanout.symlink_to(moved, target_is_directory=True)
        with self.assertRaisesRegex(ValueError, "aliased"):
            self.store()

    def test_loose_object_inspection_has_a_hard_entry_budget(self):
        with mock.patch.object(sources, "MAX_STORE_ENTRIES", 1):
            with mock.patch.object(sources.subprocess, "Popen") as popen:
                with self.assertRaisesRegex(ValueError, "too many loose"):
                    self.store()
                popen.assert_not_called()

    def test_normal_bare_store_is_supported(self):
        bare = self.root / "bare.git"
        self.git("clone", "--quiet", "--bare", "--no-hardlinks", str(self.root), str(bare))
        self.assertEqual(self.store(git_dir=bare).verify_all(), self.registry["sources"])

    def test_reachability_is_bounded_and_pinned_to_anchor_and_head(self):
        store = self.store()
        original = store._git
        with mock.patch.object(store, "_git", wraps=original) as calls:
            store.verify_all()
        commands = [call.args for call in calls.call_args_list]
        self.assertNotIn("rev-list", [command[0] for command in commands])
        self.assertIn(("merge-base", "--is-ancestor", self.commit, "HEAD"), commands)
        self.assertIn(("merge-base", "--is-ancestor", self.old_commit, self.commit), commands)
        self.git("checkout", "--quiet", "--detach", self.old_commit)
        with self.assertRaises(ValueError):
            self.store().read(self.path)

    def test_tag_object_cannot_masquerade_as_commit_locator_or_anchor(self):
        self.git("tag", "-a", "-m", "not a commit object", "snapshot")
        tag = self.git("rev-parse", "refs/tags/snapshot").decode().strip()
        registry = copy.deepcopy(self.registry)
        registry["sources"][1]["git"]["commit"] = tag
        with self.assertRaisesRegex(ValueError, "not a commit"):
            self.store(registry).read(self.path)
        registry = copy.deepcopy(self.registry)
        registry["historical_commit"] = tag
        with self.assertRaisesRegex(ValueError, "not a commit"):
            self.store(registry).read(self.path)

    def test_graft_cannot_make_disconnected_same_tree_source_reachable(self):
        tree = self.git("rev-parse", f"{self.commit}^{{tree}}").decode().strip()
        disconnected = self.git("commit-tree", tree, input=b"disconnected source\n").decode().strip()
        registry = copy.deepcopy(self.registry)
        registry["sources"][1]["git"]["commit"] = disconnected
        store = self.store(registry)
        with self.assertRaisesRegex(ValueError, "unreachable"):
            store.read(self.path)
        (self.root / ".git/info/grafts").write_text(f"{self.commit} {disconnected}\n")
        with mock.patch.object(sources.subprocess, "Popen") as popen:
            with self.assertRaisesRegex(ValueError, "info/grafts"):
                self.store(registry)
            with self.assertRaisesRegex(ValueError, "info/grafts"):
                store.read(self.path)
            popen.assert_not_called()

    def test_git_stdout_stderr_floods_and_timeout_are_bounded_and_reaped(self):
        # Adopt only this test's orphaned pipe-holder, so the fixture reaps it too.
        if sys.platform == "linux":
            libc = ctypes.CDLL(None, use_errno=True)
            previous = ctypes.c_int()
            self.assertEqual(libc.prctl(37, ctypes.byref(previous), 0, 0, 0), 0)
            self.assertEqual(libc.prctl(36, 1, 0, 0, 0), 0)
            self.addCleanup(lambda: libc.prctl(36, previous.value, 0, 0, 0))

        def reap_group(pid):
            try:
                os.killpg(pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            if sys.platform == "linux":
                while True:
                    try:
                        os.waitpid(-pid, 0)
                    except ChildProcessError:
                        break

        helper = self.root / "git"
        store = self.store()
        for mode in ("stdout", "blob-stdout", "stderr", "timeout", "held-pipes"):
            if mode == "held-pipes" and sys.platform != "linux":
                continue
            code = [f"#!{sys.executable}", "import os, signal, time", "signal.signal(signal.SIGTERM, signal.SIG_IGN)"]
            if mode in ("stdout", "blob-stdout", "stderr"):
                code += [f"fd = {2 if mode == 'stderr' else 1}", "while True: os.write(fd, b'x' * 65536)"]
            elif mode == "held-pipes":
                code += ["if os.fork(): os._exit(0)", "time.sleep(60)"]
            else:
                code += ["time.sleep(60)"]
            helper.write_text("\n".join(code) + "\n")
            helper.chmod(0o755)
            processes = []
            popen = sources.subprocess.Popen

            def started(*args, **kwargs):
                process = popen(*args, **kwargs)
                processes.append(process)
                self.addCleanup(reap_group, process.pid)
                return process

            start = time.monotonic()
            with self.subTest(mode=mode), mock.patch.dict(os.environ, {"PATH": f"{self.root}:{os.environ['PATH']}"}):
                with mock.patch.object(sources, "GIT_TIMEOUT", 0.25):
                    with mock.patch.object(sources.subprocess, "Popen", side_effect=started):
                        with self.assertRaisesRegex(ValueError, "size limit|timeout"):
                            store._git("cat-file", "blob" if mode == "blob-stdout" else "-t", self.commit,
                                       limit=3 if mode == "blob-stdout" else sources.METADATA_BYTES)
            self.assertLess(time.monotonic() - start, 3)
            self.assertEqual(len(processes), 1)
            self.assertIsNotNone(processes[0].returncode)
            self.assertTrue(processes[0].stdout.closed)
            self.assertTrue(processes[0].stderr.closed)
            reap_group(processes[0].pid)
            with self.assertRaises(ProcessLookupError):
                os.killpg(processes[0].pid, 0)


class RealRegistryTests(unittest.TestCase):
    def test_every_version_is_retrievable_and_manifest_bytes_are_unchanged(self):
        self.assertEqual(sha((ROOT / sources.REGISTRY).read_bytes()),
                         "b261764aadb43f4c6bbf198e7142b8ed9083a40ec11e023e830740334b3f62e2")
        registry = sources.load_registry(ROOT)
        store = sources.HistoricalSourceStore(ROOT, registry)
        records = store.verify_all()
        self.assertEqual(len(records), 85)
        self.assertEqual(len({record["path"] for record in records}), 71)
        self.assertEqual(Counter(role for record in records for role in record["roles"]),
                         {"cutover": 71, "original_assertion": 55, "oracle_capture": 27,
                          "oracle_previous": 1, "supplemental_before": 1, "tracked_bytecode": 1})
        raw = (ROOT / registry["coverage"]["path"]).read_bytes()
        self.assertEqual(sha(raw), registry["coverage"]["sha256"])
        manifest = json.loads(raw)
        identities = []
        for entry in manifest["files"]:
            self.assertEqual(sha(store.read(entry["path"])), entry["sha256"])
            original = store.text(entry["path"], entry.get("original_sha256", entry["sha256"]))
            actual = {f"{cls.name}::{node.name}" for cls in ast.parse(original).body
                      if isinstance(cls, ast.ClassDef) for node in cls.body
                      if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and node.name.startswith("test_")}
            expected = {f"{cls}::{name}" for cls, names in entry["classes"].items() for name in names}
            self.assertEqual(actual, expected)
            identities.extend(f"python::{entry['path']}::{method}" for method in expected)
        self.assertEqual(len(identities), registry["original_method_count"])
        self.assertEqual(sha(("\n".join(sorted(identities)) + "\n").encode()), registry["original_ids_sha256"])
        for entry in manifest["supplemental_python"]:
            if entry["path"] == "tests/test_wrapper.py":
                self.assertEqual(sha(store.read(entry["path"], entry["original_main_sha256"])), entry["original_main_sha256"])
        oracle = manifest["provenance"]["active_oracle"]
        for field in ("sha256", "historical_sha256", "previous_sha256"):
            self.assertEqual(sha(store.read(oracle["path"], oracle[field])), oracle[field])


if __name__ == "__main__":
    unittest.main()
