"""Scoped ARC-0038 validation; exact disk-root and owned process-group cleanup."""
import ctypes
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import tempfile
import time


def main():
    parent = Path.home() / ".cache/agent-test-runs"
    if shutil.disk_usage(parent).free < 8 * 1024**3:
        raise RuntimeError("insufficient validation disk space")
    if ctypes.CDLL(None).prctl(36, 1, 0, 0, 0) != 0:
        raise RuntimeError("subreaper unavailable")
    root = Path(tempfile.mkdtemp(prefix="c38-abc.", dir=parent))
    groups = []
    status = 0
    try:
        for name in ("tmp", "target", "config", "data", "logs", "fixtures"):
            (root / name).mkdir()
        env = os.environ.copy()
        for key in ("OPENSSL_DIR", "LD_LIBRARY_PATH", "RUSTC_WRAPPER", "RUSTC_WORKSPACE_WRAPPER"):
            env.pop(key, None)
        env.update(TMPDIR=str(root / "tmp"), CARGO_TARGET_DIR=str(root / "target"),
                   XDG_CONFIG_HOME=str(root / "config"), XDG_DATA_HOME=str(root / "data"),
                   CARGO_BUILD_JOBS="2", CARGO_PROFILE_TEST_DEBUG="0", CARGO_PROFILE_DEV_DEBUG="0", CARGO_INCREMENTAL="0", OPENSSL_LIB_DIR="/usr/lib",
                   OPENSSL_INCLUDE_DIR="/usr/include", OPENSSL_NO_VENDOR="1",
                   PKG_CONFIG="/usr/bin/pkg-config",
                   PKG_CONFIG_LIBDIR="/usr/lib/pkgconfig:/usr/share/pkgconfig")
        commands = [
            ["cargo", "test", "--offline", "--locked", "-j2", "--lib", "team_controller::", "--", "--test-threads=2"],
            ["cargo", "test", "--offline", "--locked", "-j2", "--lib", "coordination::native::tests::controller_support", "--", "--test-threads=2"],
            ["cargo", "test", "--offline", "--locked", "-j2", "--lib", "coordination::native::tests::durable::imports::services::controller_", "--", "--test-threads=2"],
            ["cargo", "clippy", "--offline", "--locked", "-j2", "--lib", "--", "-D", "warnings"],
        ]
        if len(sys.argv) > 1 and sys.argv[1] == "check":
            commands = [["cargo", "check", "--offline", "--locked", "-j2", "--tests"]]
        if len(sys.argv) > 1 and sys.argv[1] == "seams":
            commands = commands[1:]
        for command in commands:
            wrapped = ["/home/linuxbrew/.linuxbrew/bin/flock", "--exclusive",
                       str(parent / "arc0038-validation-2f6ebda1.lock"), *command]
            print("VALIDATE", command, flush=True)
            child = subprocess.Popen(wrapped, env=env, start_new_session=True)
            groups.append(child.pid)
            result = child.wait()
            status = status or result
    finally:
        for group in groups:
            try:
                os.killpg(group, signal.SIGTERM)
            except ProcessLookupError:
                pass
        deadline = time.monotonic() + 3
        while True:
            try:
                pid, _ = os.waitpid(-1, os.WNOHANG)
                if pid == 0:
                    if time.monotonic() >= deadline:
                        for group in groups:
                            try:
                                os.killpg(group, signal.SIGKILL)
                            except ProcessLookupError:
                                pass
                    time.sleep(0.01)
                    continue
            except ChildProcessError:
                break
        for group in groups:
            try:
                os.killpg(group, 0)
            except ProcessLookupError:
                continue
            raise RuntimeError(f"owned process group still live: {group}; retained {root}")
        shutil.rmtree(root)
        if root.exists():
            raise RuntimeError(f"cleanup failed: {root}")
        print("CLEANED", root, "groups absent; root absent", flush=True)
    return status


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))
    sys.exit(main())
