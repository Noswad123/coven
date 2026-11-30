"""Resolve frozen source bytes from local Git, without importing archived code."""

from dataclasses import dataclass
import hashlib
import json
import os
from pathlib import Path
import re
import selectors
import signal
import stat
import subprocess
import time
from types import MappingProxyType


REGISTRY = "tests/retirement/historical_sources.json"
MAX_BYTES = 16 * 1024 * 1024
GIT_TIMEOUT = 30
METADATA_BYTES = 64 * 1024
MAX_STORE_ENTRIES = 64 * 1024
ROLES = {"cutover", "original_assertion", "oracle_capture", "oracle_previous",
         "supplemental_before", "tracked_bytecode"}


def _path(value):
    if (not isinstance(value, str) or not value or value.startswith("/")
            or "\\" in value or any(ord(c) < 32 or ord(c) == 127 for c in value)
            or any(part in ("", ".", "..") for part in value.split("/"))):
        raise ValueError(f"unsafe noncanonical source path: {value!r}")
    return value


def _hex(value, length):
    if not isinstance(value, str) or not re.fullmatch(f"[0-9a-f]{{{length}}}", value):
        raise ValueError(f"invalid {length}-digit hash: {value!r}")


def _unique(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError(f"duplicate JSON key: {key}")
        result[key] = value
    return result


def _validate(registry):
    if (not isinstance(registry, dict) or set(registry) != {
            "schema_version", "historical_commit", "coverage", "original_method_count",
            "original_ids_sha256", "sources"}
            or type(registry["schema_version"]) is not int or registry["schema_version"] != 1):
        raise ValueError("invalid historical source registry schema")
    _hex(registry["historical_commit"], 40)
    _hex(registry["original_ids_sha256"], 64)
    count = registry["original_method_count"]
    if type(count) is not int or not 0 <= count <= MAX_BYTES:
        raise ValueError("invalid original method count")
    coverage = registry["coverage"]
    if not isinstance(coverage, dict) or set(coverage) != {"path", "sha256"}:
        raise ValueError("invalid coverage reference")
    _path(coverage["path"])
    _hex(coverage["sha256"], 64)
    if not isinstance(registry["sources"], list):
        raise ValueError("invalid sources list")
    seen, cutovers = set(), set()
    for record in registry["sources"]:
        if not isinstance(record, dict) or set(record) != {"path", "bytes", "sha256", "git", "roles"}:
            raise ValueError("invalid source record")
        name = _path(record["path"])
        _hex(record["sha256"], 64)
        if type(record["bytes"]) is not int or not 0 <= record["bytes"] <= MAX_BYTES:
            raise ValueError(f"invalid source byte length: {name}")
        locator = record["git"]
        if not isinstance(locator, dict) or set(locator) != {"commit", "blob"}:
            raise ValueError("invalid Git locator")
        for value in locator.values():
            _hex(value, 40)
        roles = record["roles"]
        if (not isinstance(roles, list) or not roles or any(not isinstance(role, str) or role not in ROLES for role in roles)
                or len(set(roles)) != len(roles)):
            raise ValueError("invalid source roles")
        key = (name, record["sha256"])
        if key in seen:
            raise ValueError(f"duplicate source version: {name}")
        seen.add(key)
        if "cutover" in roles:
            if name in cutovers:
                raise ValueError(f"ambiguous cutover source: {name}")
            cutovers.add(name)
    return registry


def load_registry(root, path=REGISTRY):
    """Load and validate metadata only; do not apply retirement policy."""
    root = Path(root).absolute()
    name = _path(path)
    directory = os.open("/", os.O_RDONLY | os.O_DIRECTORY)
    leaf = None
    try:
        for part in (root / name).parts[1:-1]:
            next_directory = os.open(part, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=directory)
            os.close(directory)
            directory = next_directory
        leaf = os.open((root / name).name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=directory)
        before = os.fstat(leaf)
        if not stat.S_ISREG(before.st_mode):
            raise ValueError("registry is not a regular file")
        if before.st_size > MAX_BYTES:
            raise ValueError("registry exceeds size limit")
        data = bytearray()
        while True:
            chunk = os.read(leaf, min(65536, MAX_BYTES + 1 - len(data)))
            if not chunk:
                break
            data.extend(chunk)
            if len(data) > MAX_BYTES:
                raise ValueError("registry exceeds size limit")
        after = os.fstat(leaf)
        if (before.st_size, before.st_mtime_ns, before.st_ctime_ns) != (
                after.st_size, after.st_mtime_ns, after.st_ctime_ns) or len(data) != after.st_size:
            raise ValueError("registry changed during read")
    except OSError as error:
        raise ValueError(f"missing, unsafe or aliased registry path: {name}") from error
    finally:
        if leaf is not None:
            os.close(leaf)
        os.close(directory)
    return _validate(json.loads(data, object_pairs_hook=_unique))


@dataclass(frozen=True)
class _Record:
    path: str
    bytes: int
    sha256: str
    commit: str
    blob: str
    roles: tuple

    def report(self):
        return {"path": self.path, "bytes": self.bytes, "sha256": self.sha256,
                "git": {"commit": self.commit, "blob": self.blob}, "roles": list(self.roles)}


class HistoricalSourceStore:
    def __init__(self, root, registry=None, git_dir=None):
        self.root = Path(root).absolute()
        validated = load_registry(self.root) if registry is None else _validate(registry)
        self._registry_json = json.dumps(validated)
        self._anchor = validated["historical_commit"]
        self._records = tuple(_Record(record["path"], record["bytes"], record["sha256"],
                                      record["git"]["commit"], record["git"]["blob"], tuple(record["roles"]))
                              for record in validated["sources"])
        self._versions = MappingProxyType({(record.path, record.sha256): record for record in self._records})
        self._cutovers = MappingProxyType({record.path: record for record in self._records if "cutover" in record.roles})
        self.git_dir = Path(git_dir).absolute() if git_dir is not None else self.root / ".git"
        self._blobs = {}
        self._verified = set()
        self._ancestors = set()
        self._loose_directories = {}
        self._store_check()

    @property
    def registry(self):
        return json.loads(self._registry_json)

    def _store_check(self, *oids):
        """Reject filesystem redirections with bounded, cached directory inspection."""
        def check(path, directory=False, required=False):
            try:
                mode = path.lstat().st_mode
            except FileNotFoundError:
                if required:
                    raise ValueError(f"missing Git store member: {path}")
                return False
            if not (stat.S_ISDIR(mode) if directory else stat.S_ISREG(mode)):
                raise ValueError(f"aliased or nonregular Git store member: {path}")
            return True

        for path in (*reversed(self.git_dir.parents), self.git_dir):
            check(path, directory=True, required=True)
        for name in ("commondir", "gitdir", "info/grafts", "objects/info/alternates", "objects/info/http-alternates"):
            if os.path.lexists(self.git_dir / name):
                raise ValueError(f"unsupported Git store redirection: {name}")
        check(self.git_dir / "info", directory=True)
        for name in ("HEAD", "config", "packed-refs", "shallow", "config.worktree"):
            check(self.git_dir / name, required=name == "HEAD")
        objects = self.git_dir / "objects"
        check(objects, directory=True, required=True)
        # Git can traverse implicit ancestor/tree OIDs as well as explicit blob OIDs.
        # Inspect directory entry types, not object contents; cache unchanged fanouts.
        loose_count = 0
        for prefix in range(256):
            directory = objects / f"{prefix:02x}"
            if not check(directory, directory=True):
                continue
            before = directory.lstat()
            signature = (before.st_dev, before.st_ino, before.st_mtime_ns, before.st_ctime_ns)
            cached = self._loose_directories.get(prefix)
            if cached is None or cached[0] != signature:
                count = 0
                with os.scandir(directory) as entries:
                    for entry in entries:
                        count += 1
                        if count + loose_count > MAX_STORE_ENTRIES:
                            raise ValueError("too many loose Git objects; use a packed local store")
                        if not entry.is_file(follow_symlinks=False):
                            raise ValueError(f"aliased or nonregular Git object: {entry.path}")
                after = directory.lstat()
                if signature != (after.st_dev, after.st_ino, after.st_mtime_ns, after.st_ctime_ns):
                    raise ValueError("Git object directory changed during inspection")
                cached = (signature, count)
                self._loose_directories[prefix] = cached
            loose_count += cached[1]
            if loose_count > MAX_STORE_ENTRIES:
                raise ValueError("too many loose Git objects; use a packed local store")
        refs = self.git_dir / "refs"
        check(refs, directory=True, required=True)
        pending = [refs]
        for name in ("info", "pack"):
            directory = objects / name
            if check(directory, directory=True):
                pending.append(directory)
        count = 0
        while pending:
            with os.scandir(pending.pop()) as entries:
                for entry in entries:
                    count += 1
                    if count > MAX_STORE_ENTRIES:
                        raise ValueError("too many Git metadata entries")
                    path = Path(entry.path)
                    if entry.is_dir(follow_symlinks=False):
                        check(path, directory=True, required=True)
                        pending.append(path)
                    else:
                        check(path, required=True)
        for oid in oids:
            check(objects / oid[:2] / oid[2:])

    def _git(self, *args, limit=METADATA_BYTES):
        # Do not inherit Git object/config overrides or user configuration.
        env = {key: os.environ[key] for key in ("PATH", "TMPDIR", "SYSTEMROOT") if key in os.environ}
        env.update(GIT_NO_LAZY_FETCH="1", GIT_CONFIG_GLOBAL="/dev/null",
                   GIT_CONFIG_NOSYSTEM="1", GIT_TERMINAL_PROMPT="0", LC_ALL="C")
        process = None
        try:
            self._store_check(*(arg for arg in args if re.fullmatch(r"[0-9a-f]{40}", arg)))
            process = subprocess.Popen(
                ["git", "--no-replace-objects", f"--git-dir={self.git_dir}",
                 "-c", "core.hooksPath=/dev/null", "-c", "core.fsmonitor=false", *args],
                cwd=self.root, env=env, stdin=subprocess.DEVNULL,
                stdout=subprocess.PIPE, stderr=subprocess.PIPE, start_new_session=True)
            output = bytearray()
            deadline = time.monotonic() + GIT_TIMEOUT
            with selectors.DefaultSelector() as selector:
                for stream, cap in ((process.stdout, limit), (process.stderr, METADATA_BYTES)):
                    os.set_blocking(stream.fileno(), False)
                    selector.register(stream, selectors.EVENT_READ, [cap, 0])
                while selector.get_map():
                    remaining = deadline - time.monotonic()
                    if remaining <= 0:
                        raise ValueError("historical Git source timeout")
                    for key, _ in selector.select(remaining):
                        cap, used = key.data
                        chunk = os.read(key.fd, min(65536, cap + 1 - used))
                        if not chunk:
                            selector.unregister(key.fileobj)
                            continue
                        key.data[1] += len(chunk)
                        if key.data[1] > cap:
                            raise ValueError("historical Git source output exceeds size limit")
                        if key.fileobj is process.stdout:
                            output.extend(chunk)
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise ValueError("historical Git source timeout")
            if process.wait(timeout=remaining):
                raise ValueError(f"historical Git source unavailable ({args[0]})")
            return bytes(output)
        except (OSError, subprocess.SubprocessError) as error:
            raise ValueError(f"historical Git source unavailable ({args[0]}): {error}") from error
        finally:
            if process is not None:
                # Kill the owned group even if its leader exited with pipes held by children.
                try:
                    os.killpg(process.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                process.wait()
                process.stdout.close()
                process.stderr.close()

    def read(self, path, sha256=None):
        name = _path(path)
        if sha256 is not None:
            _hex(sha256, 64)
        record = self._versions.get((name, sha256)) if sha256 is not None else self._cutovers.get(name)
        if record is None:
            raise ValueError(f"missing or ambiguous historical source: {name}")
        commit, blob = record.commit, record.blob
        if record not in self._verified:
            if not self._ancestors:
                if self._git("cat-file", "-t", self._anchor) != b"commit\n":
                    raise ValueError("historical anchor is not a commit")
                self._git("merge-base", "--is-ancestor", self._anchor, "HEAD", limit=0)
                self._ancestors.add(self._anchor)
            if commit not in self._ancestors:
                if self._git("cat-file", "-t", commit) != b"commit\n":
                    raise ValueError(f"historical locator is not a commit: {commit}")
                try:
                    self._git("merge-base", "--is-ancestor", commit, self._anchor, limit=0)
                except ValueError as error:
                    raise ValueError(f"unreachable historical commit: {commit}") from error
                self._ancestors.add(commit)
            entry = self._git("ls-tree", "-z", commit, "--", f":(literal){name}")
            expected = [f"{mode} blob {blob}\t{name}".encode() + b"\0" for mode in ("100644", "100755")]
            if entry not in expected:
                raise ValueError(f"historical commit/path/blob or regular mode mismatch: {name}")
            if blob not in self._blobs:
                if self._git("cat-file", "-t", blob) != b"blob\n":
                    raise ValueError(f"not a historical blob: {name}")
                size = self._git("cat-file", "-s", blob).strip()
                if not size.isdigit() or len(size) > 8 or int(size) != record.bytes:
                    raise ValueError(f"historical blob length mismatch: {name}")
                data = self._git("cat-file", "blob", blob, limit=record.bytes)
            else:
                data = self._blobs[blob]
            if len(data) != record.bytes or hashlib.sha256(data).hexdigest() != record.sha256:
                raise ValueError(f"historical source bytes/SHA256 mismatch: {name}")
            self._blobs[blob] = data
            self._verified.add(record)
        return self._blobs[blob]

    def text(self, path, sha256=None):
        return self.read(path, sha256).decode("utf-8")

    def verify_all(self):
        for record in self._records:
            self.read(record.path, record.sha256)
        return [record.report() for record in self._records]
