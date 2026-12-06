"""Focused normal-run validation, under the parent's external flock."""
import ctypes
import os
from pathlib import Path
import selectors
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
    root = Path(tempfile.mkdtemp(prefix="c38n.", dir=parent))
    groups = []
    status = 0
    try:
        for name in ("tmp", "target", "config", "data", "logs"):
            (root / name).mkdir()
        env = os.environ.copy()
        for key in list(env):
            if "OPENSSL" in key or key in (
                "LD_LIBRARY_PATH", "LIBRARY_PATH", "CPATH", "C_INCLUDE_PATH",
                "CPLUS_INCLUDE_PATH", "RUSTC_WRAPPER", "RUSTC_WORKSPACE_WRAPPER",
                "PKG_CONFIG_PATH", "PKG_CONFIG_SYSROOT_DIR",
            ):
                env.pop(key, None)
        env.update(TMPDIR=str(root / "tmp"), CARGO_TARGET_DIR=str(root / "target"),
                   XDG_CONFIG_HOME=str(root / "config"), XDG_DATA_HOME=str(root / "data"),
                   CARGO_BUILD_JOBS="2", CARGO_INCREMENTAL="0", OPENSSL_LIB_DIR="/usr/lib",
                   OPENSSL_INCLUDE_DIR="/usr/include", OPENSSL_NO_VENDOR="1",
                   PKG_CONFIG="/usr/bin/pkg-config", RUSTUP_AUTO_INSTALL="0",
                   PKG_CONFIG_LIBDIR="/usr/lib/pkgconfig:/usr/share/pkgconfig")
        if sys.argv[1:] == ["check"]:
            commands = [["cargo", "check", "--quiet", "--offline", "--locked", "-j2", "--lib", "--tests"]]
        elif sys.argv[1:] == ["clippy"]:
            commands = [["cargo", "clippy", "--offline", "--locked", "-j2", "--lib", "--", "-D", "warnings"]]
        else:
            filters = sys.argv[1:] or [
                "coordination::native::tests::durable::imports::services::controller_run::actual_normal_owned_",
                "handoff_reporting::native::controller::tests::",
                "team_controller::",
            ]
            commands = [
                ["cargo", "clippy", "--quiet", "--offline", "--locked", "-j2", "--lib", "--", "-D", "warnings"]
                if name == "clippy" else
                ["cargo", "test", "--quiet", "--offline", "--locked", "-j2", "--lib", name,
                 "--", "--test-threads=2", "--nocapture"] for name in filters
            ]
        print("RUN_ROOT", root, flush=True)
        for command in commands:
            print("VALIDATE", command, flush=True)
            child = subprocess.Popen(command, env=env, start_new_session=True,
                                     stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
            groups.append(child.pid)
            poll = selectors.DefaultSelector()
            poll.register(child.stdout, selectors.EVENT_READ)
            output = bytearray()
            deadline = time.monotonic() + 600
            while poll.get_map():
                if time.monotonic() >= deadline:
                    raise RuntimeError("validation timeout")
                for key, _ in poll.select(0.1):
                    block = os.read(key.fileobj.fileno(), 8192)
                    if not block:
                        poll.unregister(key.fileobj)
                        continue
                    output.extend(block)
                    if len(output) > 2 * 1024**2:
                        raise RuntimeError("bounded log limit exceeded")
            result = child.wait()
            print(output.decode(errors="replace"), end="", flush=True)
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
            except ChildProcessError:
                break
            if pid == 0:
                if time.monotonic() >= deadline:
                    for group in groups:
                        try:
                            os.killpg(group, signal.SIGKILL)
                        except ProcessLookupError:
                            pass
                time.sleep(0.01)
        for group in groups:
            try:
                os.killpg(group, 0)
            except ProcessLookupError:
                continue
            raise RuntimeError(f"owned process group remains; retained {root}")
        shutil.rmtree(root)
        if root.exists():
            raise RuntimeError(f"cleanup failed: {root}")
        print("CLEANED", root, "descendants reaped; groups absent; root absent", flush=True)
    return status


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))
    signal.signal(signal.SIGINT, lambda *_: sys.exit(130))
    sys.exit(main())
