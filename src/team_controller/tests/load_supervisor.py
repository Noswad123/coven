#!/usr/bin/env python3
"""Opt-in finite ARC-0038 load MEASUREMENT, not qualification or a retry runner.

One offline locked opt0/debug2 build, then exactly the declared matrix if time
permits. Standard library only. No provider, policy, deadline, or CoW changes.
"""
import argparse
import collections
import ctypes
import fcntl
import json
import os
from pathlib import Path
import selectors
import select
import shutil
import signal
import stat
import statistics
import subprocess
import sys
import tempfile
import time

ENTRY = "coordination::native::tests::durable::imports::services::controller_run::load_entry"
WAVES = (("normal", 1), ("metadata", 1), ("normal", 2), ("ipc_stop", 1),
         ("metadata", 2), ("normal", 4), ("ipc_stop", 2), ("metadata", 4),
         ("normal", 1), ("ipc_stop", 4), ("metadata", 1), ("normal", 2),
         ("normal", 1), ("normal", 1))
ROW_KEYS = {"version", "sample", "pid", "child", "kind", "metric", "detail",
            "start_us", "end_us", "duration_us", "status"}
METRICS = {"provision", "run_return", "active_observed", "control_unit", "apply",
           "semantic_setup", "semantic_request", "import_bundle", "verify", "import",
           "checkpoint", "semantic_completed", "terminal_report", "resource_join",
           "controller_reaped", "stop_request", "parent_ipc_shutdown_initiated", "parent_ipc_shutdown_completed", "gate_close",
           "native_cleanup", "global_stop_wait", "reporting", "metadata_operation",
           "sample_outcome", "not_started", "go", "native_wait", "observation_threshold", "native_termination"}
STATUSES = {"ok", "error", "unknown", "harness_error", "refused", "storage_limit",
            "received", "threshold", "support_expired", "not_started", "stopped", "stopped_unknown", "suppressed", "censored"}
LOG_LIMIT = 2 * 1024**2


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def identity(pid):
    try:
        fields = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()
        return int(fields[19])  # Linux stat field 22, unaffected by spaces in comm.
    except (FileNotFoundError, ProcessLookupError):
        return None


def process_parent(pid):
    try:
        return int(Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()[1])
    except (FileNotFoundError, ProcessLookupError):
        return None


def task_children(pid):
    found = set()
    try:
        tasks = list(Path(f"/proc/{pid}/task").iterdir())
    except (FileNotFoundError, ProcessLookupError):
        return found
    for task in tasks:
        try:
            found.update(int(p) for p in (task / "children").read_text().split())
        except (FileNotFoundError, ProcessLookupError):
            continue
    return found


def pidfd_alive(fd):
    poll = select.poll()
    poll.register(fd, select.POLLIN | select.POLLHUP | select.POLLERR)
    return not poll.poll(0)


def direct_child_custody(fd):
    try:
        os.waitid(os.P_PIDFD, fd, os.WEXITED | os.WNOHANG | os.WNOWAIT)
        return True
    except ChildProcessError:
        return False


class OwnedProcesses:
    """Subreaper + every task's children, including descendants which setsid."""
    def __init__(self):
        libc = ctypes.CDLL(None, use_errno=True)
        require(libc.prctl(36, 1, 0, 0, 0) == 0, "subreaper unavailable")
        value = ctypes.c_int()
        require(libc.prctl(37, ctypes.byref(value), 0, 0, 0) == 0 and value.value == 1,
                "subreaper not confirmed")
        require(hasattr(os, "pidfd_open") and hasattr(signal, "pidfd_send_signal"),
                "PID-identity-safe signaling unavailable")
        self.known = {}
        self.status = {}
        self.parents = set()
        self.self_token = (os.getpid(), identity(os.getpid()))
        self.self_fd = os.pidfd_open(os.getpid())
        # Never adopt a pre-existing child (or its future orphan) as our workload.
        self.preexisting = {(pid, identity(pid)) for pid in task_children(os.getpid())}
        self.allow_unknown_orphans = not self.preexisting
        self.ambiguous = False

    def parent_live(self, token):
        fd = self.self_fd if token == self.self_token else self.known.get(token)
        return fd is not None and identity(token[0]) == token[1] and pidfd_alive(fd)

    def accept_child(self, parent, token, fd):
        """Late validation, after enumeration/open, while both pidfds are held."""
        pid, birth = token
        if not self.parent_live(parent) or identity(pid) != birth:
            return False
        ppid = process_parent(pid)
        if ppid != parent[0]:
            return False
        if parent == self.self_token:
            if token in self.preexisting:
                return False
            if token not in self.known and token not in self.parents:
                if not self.allow_unknown_orphans or not direct_child_custody(fd):
                    self.ambiguous = True
                    return False
        elif not pidfd_alive(fd):
            return False
        # PPID/start must still describe the same child, and a recycled/exited
        # enumerated parent must NOT authorize registration of another process.
        return (identity(pid) == birth and process_parent(pid) == ppid
                and self.parent_live(parent)
                and (direct_child_custody(fd) if parent == self.self_token else pidfd_alive(fd)))

    def spawned(self, process):
        birth = identity(process.pid)
        require(birth is not None, "owned process identity absent")
        token = (process.pid, birth)
        fd = os.pidfd_open(process.pid)
        if identity(process.pid) != birth or process_parent(process.pid) != os.getpid():
            os.close(fd)
            raise RuntimeError("foreign spawned identity")
        self.known[token] = fd
        self.parents.add(token)
        self.status.pop(process.pid, None)
        return token

    def discover(self):
        todo = [self.self_token]
        seen = set()
        while todo:
            parent, expected = todo.pop()
            parent_token = (parent, expected)
            if parent_token in seen or not self.parent_live(parent_token):
                continue
            seen.add(parent_token)
            for pid in task_children(parent):
                birth = identity(pid)
                if birth is None:
                    continue
                token = (pid, birth)
                if token in self.preexisting:
                    continue
                require(len(self.known) < 4096 or token in self.known, "bounded descendant inventory exhausted")
                if token not in self.known:
                    try:
                        fd = os.pidfd_open(pid)
                    except ProcessLookupError:
                        continue
                    if not self.accept_child(parent_token, token, fd):
                        os.close(fd)
                        continue
                    self.known[token] = fd
                todo.append(token)
        for token, fd in list(self.known.items()):
            if identity(token[0]) != token[1]:
                os.close(fd)
                del self.known[token]
        return set(self.known)

    def reap(self):
        # Do not steal statuses from excluded/pre-existing children.
        for token, fd in list(self.known.items()):
            try:
                if not direct_child_custody(fd):
                    continue
                pid, status = os.waitpid(token[0], os.WNOHANG)
            except ChildProcessError:
                continue
            if pid:
                self.status[pid] = os.waitstatus_to_exitcode(status)

    def send(self, token, sig):
        fd = self.known.get(token)
        if fd is None or not pidfd_alive(fd):
            return
        try:
            # Held since actual owned-child discovery: never reopen a recycled PID.
            signal.pidfd_send_signal(fd, sig)
        except ProcessLookupError:
            pass

    def empty(self):
        live = self.discover()
        self.reap()
        live = {token for token in live if identity(token[0]) == token[1]}
        final = self.discover()  # This scan may itself discover ambiguous custody.
        return not self.ambiguous and not live and not final

    def close(self):
        for fd in self.known.values():
            if fd is not None:
                os.close(fd)
        self.known.clear()
        os.close(self.self_fd)


def filesystem(path):
    matches = []
    for line in Path("/proc/self/mountinfo").read_text().splitlines():
        left, right = line.split(" - ", 1)
        mount = Path(left.split()[4].replace("\\040", " ").replace("\\134", "\\"))
        if path == mount or mount in path.parents:
            matches.append((len(str(mount)), right.split()[0]))
    return max(matches)[1] if matches else None


def environment(original_home, directory):
    # No credential/provider environment is forwarded into measurement fixtures.
    env = {"PATH": os.environ.get("PATH", "/usr/bin:/bin"), "LANG": "C", "LC_ALL": "C",
           "CARGO_HOME": os.environ.get("CARGO_HOME", str(original_home / ".cargo")),
           "RUSTUP_HOME": os.environ.get("RUSTUP_HOME", str(original_home / ".rustup")),
           "RUSTUP_AUTO_INSTALL": "0", "CARGO_BUILD_JOBS": "2", "CARGO_INCREMENTAL": "0",
           "CARGO_PROFILE_TEST_OPT_LEVEL": "0", "CARGO_PROFILE_TEST_DEBUG": "2",
           "OPENSSL_LIB_DIR": "/usr/lib", "OPENSSL_INCLUDE_DIR": "/usr/include",
           "OPENSSL_NO_VENDOR": "1", "PKG_CONFIG": "/usr/bin/pkg-config",
           "PKG_CONFIG_LIBDIR": "/usr/lib/pkgconfig:/usr/share/pkgconfig"}
    for key, leaf in (("HOME", "h"), ("TMPDIR", "t"), ("XDG_CACHE_HOME", "c"),
                      ("XDG_CONFIG_HOME", "f"), ("XDG_DATA_HOME", "d"), ("XDG_STATE_HOME", "s")):
        child = directory / leaf
        child.mkdir()
        env[key] = str(child)
    return env


class Stream:
    """Binary sinks must return explicit byte counts; failed writes poison capture."""
    def __init__(self, process, log, limit, callback, *, line_limit=None):
        self.process, self.log, self.limit, self.callback = process, log, limit, callback
        self.line_limit = min(limit, LOG_LIMIT) if line_limit is None else line_limit
        require(0 < self.line_limit <= min(limit, LOG_LIMIT), "invalid bounded line limit")
        self.partial = bytearray()
        self.bytes = self.dropped = 0
        self.parser_dropped = self.overlong_lines = 0
        self.discarding = self.finished = False
        self.write_failed = False

    def feed(self, block):
        require(not self.finished, "stream already finalized")
        require(not self.write_failed, "log write failed")
        saved = memoryview(block)[:max(0, self.limit - self.bytes)]
        written = 0
        try:
            while written < len(saved):
                count = self.log.write(saved[written:])
                require(type(count) is int and 0 < count <= len(saved) - written,
                        "invalid binary log write progress")
                written += count
                self.bytes += count
        except BaseException:
            # An exception can follow unreported I/O progress. Count only
            # acknowledged bytes and never let this capture become complete.
            self.write_failed = True
            self.partial.clear()
            raise
        self.dropped += len(block) - len(saved)
        if self.dropped:
            self.partial.clear()
            return  # No callbacks may consume an incompletely saved chunk.
        position = 0
        while position < len(block):
            newline = block.find(b"\n", position)
            end = len(block) if newline < 0 else newline
            size = end - position
            if self.discarding:
                self.parser_dropped += size + (newline >= 0)
            elif len(self.partial) + size > self.line_limit:
                # Count the entire discarded record, including its newline if
                # present. Never interpret an oversized record's tail as a row.
                self.parser_dropped += len(self.partial) + size + (newline >= 0)
                self.overlong_lines += 1
                self.partial.clear()
                self.discarding = True
            else:
                self.partial.extend(memoryview(block)[position:end])
            if newline < 0:
                break
            if not self.discarding:
                line = bytes(self.partial)
                self.partial.clear()
                self.callback(line)
            self.discarding = False
            position = end + 1

    def finish(self):
        require(not self.write_failed, "log write failed")
        if not self.finished:
            self.finished = True
            if self.partial:
                line = bytes(self.partial)
                self.partial.clear()
                self.callback(line)  # A bounded final line need not end in LF.

    def check_complete(self):
        require(not self.write_failed, "log write failed")
        require(self.finished, "stream not finalized")
        require(not self.dropped, "bounded log file overflow")
        require(not self.overlong_lines, "bounded line parser overflow")


def pump(selector, tracker, delay=.05):
    tracker.discover()
    tracker.reap()
    for key, _ in selector.select(delay):
        block = os.read(key.fileobj.fileno(), 8192)
        if block:
            try:
                key.data.feed(block)
            except BaseException:
                selector.unregister(key.fileobj)
                key.fileobj.close()
                raise
        else:
            try:
                key.data.finish()
            finally:
                selector.unregister(key.fileobj)
                key.fileobj.close()


def build(repo, root, home, tracker, selector, deadline):
    folder = root / "b"
    folder.mkdir()
    env = environment(home, folder)
    target = folder / "target"
    env["CARGO_TARGET_DIR"] = str(target)
    executables = []
    def artifact(line):
        try:
            item = json.loads(line)
        except (ValueError, UnicodeError):
            return
        if (item.get("reason") == "compiler-artifact" and item.get("target", {}).get("name") == "coven"
                and "lib" in item.get("target", {}).get("kind", []) and item.get("profile", {}).get("test")
                and item.get("executable")):
            executable = Path(item["executable"]).resolve()
            require(target.resolve() in executable.parents and executable.is_file(), "foreign build artifact")
            executables.append(executable)
    with (folder / "build.log").open("wb") as log:
        process = subprocess.Popen(["cargo", "test", "--offline", "--locked", "-j2", "--lib",
                                    "--no-run", "--message-format=json"], cwd=repo, env=env,
                                   stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                                   stderr=subprocess.STDOUT, start_new_session=True)
        tracker.spawned(process)
        tracker.discover()
        stream = Stream(process, log, 8 * 1024**2, artifact)
        selector.register(process.stdout, selectors.EVENT_READ, stream)
        while selector.get_map() or process.pid not in tracker.status:
            require(time.monotonic() < deadline, "build exhausted measurement launch window")
            pump(selector, tracker)
        process.returncode = tracker.status[process.pid]
        require(process.returncode == 0, "build failed before measurement; no samples run")
        stream.check_complete()
    require(len(set(executables)) == 1, "one libtest executable required")
    require(tracker.empty(), "build descendants not finalized")
    return executables[0]


def rust_harness_safety_check(executable, root, home, tracker, selector, deadline):
    """One pure regression, resolved from this binary. NO load flag or fixture run."""
    folder = root / "q"
    folder.mkdir()
    env = environment(home, folder)
    require(not any(k.startswith("COVEN_T_LOAD_") for k in env), "pure check cannot enable load")
    suffix = "::load_stop_classification_requires_target_and_positive_cleanup_witnesses"
    matches = []

    def inventory(line):
        if line.endswith(b": test"):
            name = line[:-6].decode("ascii")
            if name.startswith("team_controller::") and name.endswith(suffix):
                matches.append(name)

    def execute(arguments, label, callback):
        with (folder / f"{label}.log").open("wb") as log:
            process = subprocess.Popen([str(executable), *arguments], cwd=folder, env=env,
                                       stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                                       stderr=subprocess.STDOUT, start_new_session=True)
            tracker.spawned(process)
            stream = Stream(process, log, 512 * 1024, callback)
            selector.register(process.stdout, selectors.EVENT_READ, stream)
            while selector.get_map() or process.pid not in tracker.status:
                require(time.monotonic() < deadline, "pure harness check timeout")
                pump(selector, tracker)
            process.returncode = tracker.status[process.pid]
            require(process.returncode == 0, "pure harness check failed")
            stream.check_complete()
        require(tracker.empty(), "pure check descendants not finalized")

    execute(["--list", "--format", "terse"], "inventory", inventory)
    require(len(matches) == 1, "one exact pure stop regression must resolve from binary inventory")
    confirmed = []
    def checked(line):
        if b"test result: ok. 1 passed; 0 failed;" in line:
            confirmed.append(True)
    execute(["--exact", matches[0], "--test-threads=1", "--nocapture"], "stop-check", checked)
    require(len(confirmed) == 1, "pure stop regression must execute exactly once")
    return {"exact_test": matches[0], "status": "ok", "load_enabled": False, "workload_samples": 0}


def statistics_for(values):
    return {"n": len(values), "observed": len(values), "median_us": statistics.median(values) if values else None,
            "slowest_us": max(values) if values else None}


def measurement_window(after_build):
    return {"begin": after_build, "launch_end": after_build + 900,
            "observe_end": after_build + 1020, "finish_end": after_build + 1200}


def shutdown_policy(requested, finish_end):
    return {"requested": requested, "grace_end": min(requested + 145, finish_end - 15),
            "reap_end": finish_end - 5}


def operation_notice(sample, item, completed=False):
    op = item["operation"]
    require(isinstance(op, int) and 0 <= op < 4, "invalid operation notice")
    operations = sample.setdefault("operations", {})
    if not completed:
        require(op not in operations, "duplicate operation start")
        operations[op] = dict(item)
        sample.setdefault("pending_operations", {})[op] = item["start_us"]
    else:
        require(op in operations and "end_us" not in operations[op], "unmatched/duplicate operation end")
        require(item["pid"] == operations[op]["pid"] and item["end_us"] >= operations[op]["start_us"]
                and item["status"] in STATUSES, "invalid operation completion")
        operations[op].update(item)
        sample.setdefault("pending_operations", {}).pop(op, None)


def observe_inflight(sample, now_us):
    for op, start in sample.get("pending_operations", {}).items():
        if now_us - start > 15_000_000 and op not in sample.setdefault("threshold_seen", []):
            sample["threshold_seen"].append(op)
            sample["observer_thresholds"] += 1


def summarize(samples, waves):
    teams, calls = {}, {}
    endpoints = ("run_return", "active_observed", "semantic_completed", "terminal_report", "resource_join",
                 "controller_reaped", "gate_close", "parent_ipc_shutdown_initiated", "parent_ipc_shutdown_completed", "native_cleanup", "terminal_received")
    finish_metrics = set(endpoints)-{"run_return","active_observed"}
    for kind in ("normal", "ipc_stop", "metadata"):
        for concurrency in (1, 2, 4):
            group = [s for s in samples if s["kind"] == kind and s["concurrency"] == concurrency]
            label = f"{kind}/{concurrency}"
            counts = collections.Counter(s["outcome"] for s in group)
            headline, conditional, completed_times, failure_times = (collections.defaultdict(list) for _ in range(4))
            missing = collections.Counter()
            completed_n = 0
            per_call = collections.defaultdict(list)
            for sample in group:
                rows = sample["rows"]
                run = next((r["start_us"] for r in rows if r["metric"] == "run_return" and not r["child"]), None)
                stop = next((r["start_us"] for r in rows if r["metric"] == "stop_request" and not r["child"]), None)
                success = {}
                for metric in (() if kind == "metadata" else endpoints):
                    if metric == "terminal_received":
                        candidates = [r for r in rows if r["metric"] == "reporting" and r["detail"] == 6 and r["status"] == "received"]
                    else:
                        parent = metric in ("run_return", "active_observed", "controller_reaped", "parent_ipc_shutdown_initiated", "parent_ipc_shutdown_completed")
                        candidates = [r for r in rows if r["metric"] == metric and r["status"] == "ok" and r["child"] != parent]
                    if candidates:
                        success[metric] = max(candidates, key=lambda r:r["end_us"])
                    elif sample["attempted"]:
                        missing[metric] += 1
                completed = (kind == "normal" and sample["outcome"] == "ok"
                             and all(m in success for m in ("semantic_completed", "terminal_report", "resource_join", "controller_reaped")))
                completed_n += int(completed)
                for metric, row in success.items():
                    if run is None:
                        continue
                    value = row["duration_us"] if metric in ("run_return", "active_observed") else row["end_us"]-run
                    conditional[metric].append(value)
                    # Startup endpoints can succeed before later failure. Normal
                    # FINISH headlines require the overall Completed cohort.
                    if kind != "normal" or metric not in finish_metrics or completed:
                        headline[metric].append(value)
                    if completed:
                        completed_times[metric].append(value)
                    if stop is not None and row["end_us"] >= stop:
                        if sample["outcome"] in ("stopped", "stopped_unknown"):
                            headline[f"stop_to_{metric}"].append(row["end_us"]-stop)
                failure_origin = run if run is not None else next((r["start_us"] for r in rows if r["metric"] == "go"), None)
                if sample["outcome"] in ("error", "harness_error", "unknown", "censored", "support_expired", "threshold") and failure_origin is not None:
                    failed = [r["end_us"] for r in rows if r["status"] in ("error", "harness_error", "unknown") and r["metric"] not in ("native_termination", "reporting")]
                    end = min(failed) if failed else max((r["end_us"] for r in rows), default=failure_origin)
                    failure_times[sample["outcome"]].append(max(0,end-failure_origin))
                for row in rows:
                    if row["metric"] in ("apply", "control_unit", "semantic_setup", "semantic_request", "import_bundle", "verify", "import", "checkpoint", "metadata_operation", "global_stop_wait", "provision", "run_return", "active_observed"):
                        bucket = row["status"]
                        if row["metric"] == "metadata_operation" and row["duration_us"] > 15_000_000:
                            bucket = "late_completed" if bucket == "ok" else f"late_{bucket}"
                        per_call[(row["metric"], bucket, row["detail"])].append(row["duration_us"])
            reporting = collections.Counter(r["status"] for s in group for r in s["rows"] if r["metric"] == "reporting")
            teams[label] = {"planned": len(group), "attempted":sum(s["attempted"] for s in group),
                            "not_started":sum(not s["attempted"] for s in group), "outcomes": dict(counts), "reporting_outcomes": dict(reporting),
                            "dropped_metric_rows": sum(s["metric_dropped"] for s in group),
                            "headline_success_only": {m: statistics_for(v) for m,v in headline.items()},
                            "conditional_endpoint_success":{m:statistics_for(v) for m,v in conditional.items()},
                            "normal_completed_cohort":{"n":completed_n,"latencies":{m:statistics_for(v) for m,v in completed_times.items()}},
                            "time_to_failure_unknown_censored":{m:statistics_for(v) for m,v in failure_times.items()},
                            "missing_success_milestones_among_attempted":dict(missing)}
            calls[label] = {f"{m}/{status}/{detail}": statistics_for(v) for (m, status, detail), v in per_call.items()}
    return {"type": "summary", "teams": teams, "correlated_call_statistics": calls, "waves": waves,
            "interpretation": {"small_n": "four normal teams per concurrency: median and slowest, NOT p99",
                "nested": "import/verify/checkpoint are nested in import_bundle; do not add them again",
                "provision": "detail 1 is nested directory enrollment; detail 0 is whole fixture provision before GO",
                "overlap": "actual_observed_overlap uses Run/metadata intervals, not assumed provider overlap",
                "failures": "success-only endpoint n and normal Completed cohort are separate from failure/unknown/censored times and missing milestones",
                "synthetic_ack_delay_ms": 200, "held_sibling_barrier": "intentional fixture delay",
                "scripted_review": "not real human waiting", "scheduled_global_stop_wait_ms": 5000,
                "headline": "no synthetic delay is subtracted", "native_termination": "local reap is NOT native termination proof",
                "metadata": "ordinary semantic API, not a live controller or a prediction for a longer controller deadline",
                "qualification": "measurement only; existing full 510 qualification remains blocked"}}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--lock-existing", required=True, type=Path)
    args = parser.parse_args()
    require(sys.platform == "linux", "Linux only")
    home = Path.home().resolve()
    base = home / ".cache/agent-test-runs"
    require(base.is_dir() and not base.is_symlink() and base.stat().st_uid == os.getuid(), "verified existing owned cache parent required")
    require(filesystem(base.resolve()) == "btrfs", "unchanged disk-backed btrfs required")
    require(shutil.disk_usage(base).free > 8 * 1024**3, "need more than 8 GiB free")
    lock_path = args.lock_existing.absolute()
    require(lock_path.parent.resolve() == base.resolve(), "lock must be explicitly inside run cache")
    lock = os.open(lock_path, os.O_RDONLY | os.O_NOFOLLOW | os.O_CLOEXEC)
    info = os.fstat(lock)
    require(stat.S_ISREG(info.st_mode) and info.st_uid == os.getuid() and info.st_nlink == 1, "foreign lock")
    fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)  # Never create, truncate, unlink or touch an old lock.
    tracker, selector = OwnedProcesses(), selectors.DefaultSelector()
    root = Path(tempfile.mkdtemp(prefix="l38.", dir=base))
    samples, wave_records = [], []
    sample_id = 0
    for wave, (kind, count) in enumerate(WAVES, 1):
        for _ in range(count):
            sample_id += 1
            samples.append(dict(id=sample_id, wave=wave, kind=kind, concurrency=count,
                                outcome="not_started", rows=[], attempted=False, observer_thresholds=0,
                                metric_dropped=0, exit_code=None, launch_us=None, go_us=None))
    build_deadline = time.monotonic()+600
    # Failure-only build teardown envelope. A successful build starts an entirely
    # separate measurement clock, after all compiler descendants are finalized.
    finish_end = build_deadline+60
    origin_us = None
    status, cleanup_ok, error = 0, False, None
    safety_check = None
    parents, logs = {}, []
    previous = {}
    def interrupted(number, _frame):
        raise KeyboardInterrupt(number)
    for sig in (signal.SIGINT, signal.SIGTERM):
        previous[sig] = signal.signal(sig, interrupted)
    def sample_line(sample, line):
        for prefix in (b"COVEN_LOAD ", b"COVEN_LOAD_READY ", b"COVEN_LOAD_START ", b"COVEN_LOAD_OP_END ", b"COVEN_LOAD_STOP ", b"COVEN_LOAD_END "):
            position = line.find(prefix)  # libtest may prefix the first stdout line.
            if position < 0:
                continue
            item = json.loads(line[position + len(prefix):])
            require(item.get("sample") == sample["id"], "uncorrelated measurement")
            if prefix == b"COVEN_LOAD ":
                require(set(item) == ROW_KEYS and item["metric"] in METRICS and item["status"] in STATUSES
                        and item["kind"] == sample["kind"], "invalid fixed metric schema")
                require(all(isinstance(item[k], int) and not isinstance(item[k], bool) and item[k] >= 0
                            for k in ("sample", "pid", "detail", "start_us", "end_us", "duration_us")), "invalid numeric metric")
                require(item["end_us"] >= item["start_us"] and item["duration_us"] == item["end_us"] - item["start_us"], "invalid duration")
                if len(sample["rows"]) < 4096:
                    sample["rows"].append(item)
                else:
                    sample["metric_dropped"] += 1
            elif prefix == b"COVEN_LOAD_READY ":
                require("ready_us" not in sample, "duplicate READY")
                sample["ready_us"] = item["ready_us"]
            elif prefix == b"COVEN_LOAD_START ":
                require(set(item)=={"sample","pid","operation","start_us","logical_at_ms","approval_from_ms","approval_through_ms"}, "invalid operation start schema")
                require(all(isinstance(item[k],int) and not isinstance(item[k],bool) and item[k]>=0 for k in ("pid","operation","start_us","logical_at_ms","approval_from_ms","approval_through_ms")), "invalid operation start values")
                operation_notice(sample,item)
            elif prefix == b"COVEN_LOAD_OP_END ":
                require(set(item)=={"sample","pid","operation","end_us","status"} and isinstance(item["end_us"],int) and item["end_us"]>=0, "invalid operation end schema")
                operation_notice(sample,item,completed=True)
            elif prefix == b"COVEN_LOAD_STOP ":
                require(set(item)=={"sample","stop_issued","stop_request_us","parent_ipc_shutdown_initiated_us","parent_ipc_shutdown_completed_us","parent_ipc_shutdown_succeeded","child_gate_close_us","cleanup_present","cleanup_joined","cleanup_unknown","resource_joined","local_reaped"}, "invalid stop evidence schema")
                require(all(item[k] is None or isinstance(item[k],bool) for k in ("stop_issued","parent_ipc_shutdown_succeeded","cleanup_present","cleanup_joined","cleanup_unknown","resource_joined","local_reaped")) and all(item[k] is None or isinstance(item[k],int) and not isinstance(item[k],bool) and item[k]>=0 for k in ("stop_request_us","parent_ipc_shutdown_initiated_us","parent_ipc_shutdown_completed_us","child_gate_close_us")), "invalid stop evidence values")
                sample["stop_evidence"] = item
            else:
                sample["metric_dropped"] += item["dropped"]
            return
    try:
        executable = build(Path(__file__).resolve().parents[3], root, home, tracker, selector, build_deadline)
        safety_deadline = time.monotonic()+60
        finish_end = safety_deadline+60  # Failure-only safety-check teardown, not measurement time.
        safety_check = rust_harness_safety_check(executable,root,home,tracker,selector,safety_deadline)
        window = measurement_window(time.monotonic())
        launch_end, observe_end, finish_end = (window[k] for k in ("launch_end","observe_end","finish_end"))
        origin_us = time.clock_gettime_ns(time.CLOCK_MONOTONIC)//1000
        for wave, (kind, count) in enumerate(WAVES, 1):
            if time.monotonic() >= launch_end:
                break
            current = [s for s in samples if s["wave"] == wave]
            for sample in current:
                folder = root / f"s{sample['id']:02}"
                folder.mkdir()
                sample["folder"] = folder
                env = environment(home, folder)
                env.update(COVEN_K_WITNESS_BACKEND="append", COVEN_T_QUALIFICATION_PROFILE="append-live-directory-enrolled",
                           COVEN_T_OWNERSHIP_LOG_SYNC="all", COVEN_T_LOAD_MEASUREMENT="1",
                           COVEN_T_LOAD_KIND=kind, COVEN_T_LOAD_SAMPLE=str(sample["id"]), COVEN_T_LOAD_ORIGIN_US=str(origin_us))
                process = subprocess.Popen([str(executable), "--exact", ENTRY, "--test-threads=2", "--nocapture"],
                                           cwd=folder, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                           stderr=subprocess.STDOUT, start_new_session=True)
                sample["attempted"] = True
                sample["outcome"] = "running"
                sample["launch_us"] = time.clock_gettime_ns(time.CLOCK_MONOTONIC) // 1000 - origin_us
                token = tracker.spawned(process)
                parents[sample["id"]] = (process, token)
                log = (folder / "sample.log").open("wb")
                logs.append(log)
                stream = Stream(process, log, LOG_LIMIT, lambda line, s=sample: sample_line(s, line))
                sample["stream"] = stream
                selector.register(process.stdout, selectors.EVENT_READ, stream)
            # Align workload starts, never Owner units. Failed setup processes do
            # not hold their ready peers hostage, and are not retried/replaced.
            while not all("ready_us" in s or parents[s["id"]][0].pid in tracker.status for s in current):
                require(time.monotonic() < launch_end, "setup barrier exhausted launch window")
                pump(selector, tracker)
            for sample in current:
                process, _ = parents[sample["id"]]
                if "ready_us" in sample and process.pid not in tracker.status:
                    try:
                        process.stdin.write(f"GO {sample['id']}\n".encode())
                        process.stdin.flush()
                        sample["go_us"] = time.clock_gettime_ns(time.CLOCK_MONOTONIC) // 1000 - origin_us
                    except BrokenPipeError:
                        sample["go_failed"] = True  # No retry; still release the other ready peers.
                try:
                    process.stdin.close()
                except BrokenPipeError:
                    sample["go_failed"] = True
            while selector.get_map() or not tracker.empty():
                require(time.monotonic() < observe_end, "observation stopped for cooperative cleanup reserve")
                pump(selector, tracker)
                now_us = time.clock_gettime_ns(time.CLOCK_MONOTONIC) // 1000 - origin_us
                for sample in current:
                    observe_inflight(sample,now_us)  # END notices clear inflight immediately, not at session flush.
            for sample in current:
                process, _ = parents[sample["id"]]
                sample["exit_code"] = tracker.status.get(process.pid)
                process.returncode = sample["exit_code"]
                outcomes = [r["status"] for r in sample["rows"] if r["metric"] == "sample_outcome" and not r["child"]]
                sample["outcome"] = outcomes[-1] if outcomes else "harness_error"
                if sample["exit_code"] != 0 or sample["outcome"] == "harness_error":
                    sample["outcome"] = "harness_error"
                    status = 1
                sample["stream"].check_complete()
                require(not sample["metric_dropped"], "measurement metric rows dropped")
                sample["metadata_attempted"] = len(sample.get("operations",{}))
                sample["metadata_not_started"] = 4 - sample["metadata_attempted"] if kind == "metadata" else 0
            starts = [s["go_us"] for s in current if s["go_us"] is not None]
            intervals = []
            for sample in current:
                rows = sample["rows"]
                begin_rows = [r["start_us"] for r in rows if r["metric"] in ("run_return", "metadata_operation") and not r["child"]]
                end_rows = [r["end_us"] for r in rows if r["metric"] in ("controller_reaped", "metadata_operation") and not r["child"]]
                if begin_rows and end_rows:
                    intervals.extend(((min(begin_rows), 1), (max(end_rows), -1)))
            active = peak = 0
            for _, delta in sorted(intervals):
                active += delta
                peak = max(peak, active)
            wave_records.append(dict(wave=wave, kind=kind, concurrency=count, go_skew_us=max(starts)-min(starts) if starts else None,
                                     launch_skew_us=max(s["launch_us"] for s in current)-min(s["launch_us"] for s in current),
                                     actual_observed_overlap=peak, descendants_finalized=True))
    except KeyboardInterrupt as exc:
        status, error = 128 + (exc.args[0] if exc.args and isinstance(exc.args[0], int) else 2), "interrupted"
    except Exception as exc:
        status, error = 1, type(exc).__name__
    finally:
        for sig in previous:
            signal.signal(sig, lambda *_: None)  # Finish bounded teardown after catchable interruption.
        # Stop owned parents first: their IPC closes and the ACTUAL child gate
        # observes EOF. Leave the original native cleanup allowance intact.
        try:
            for sample in samples:
                if sample["outcome"] == "running":
                    sample["outcome"] = "censored"
            port_parents = set()
            for sample in samples:
                if sample["id"] in parents and sample["go_us"] is not None:
                    process, token = parents[sample["id"]]
                    if process.pid not in tracker.status:
                        (sample["folder"] / "load-stop").touch(exist_ok=True)
                        port_parents.add(token)
            for token in tracker.parents:
                if token[0] not in tracker.status and token not in port_parents:
                    tracker.send(token, signal.SIGTERM)  # No live measurement stop port: parent exit closes IPC.
            policy = shutdown_policy(time.monotonic(),finish_end)
            while not tracker.empty() and time.monotonic() < policy["grace_end"]:
                pump(selector, tracker, .1)
            if not tracker.empty():
                for token in tracker.discover():
                    tracker.send(token, signal.SIGKILL)
            while not tracker.empty() and time.monotonic() < policy["reap_end"]:
                pump(selector, tracker, .05)
            cleanup_ok = tracker.empty()
            if not cleanup_ok:
                status = status or 1
        except Exception as exc:
            status, error = status or 1, "cleanup: " + type(exc).__name__
        for log in logs:
            log.close()
        selector.close()
        for sample in samples:
            if sample["id"] in parents:
                process, _ = parents[sample["id"]]
                sample["exit_code"] = tracker.status.get(process.pid)
                process.returncode = sample["exit_code"]
            if "stream" in sample:
                stream = sample["stream"]
                sample.update(log_dropped_bytes=stream.dropped,
                              log_write_failed=stream.write_failed,
                              parser_dropped_bytes=stream.parser_dropped,
                              parser_overlong_lines=stream.overlong_lines)
                if stream.write_failed or stream.dropped or stream.overlong_lines or sample["metric_dropped"]:
                    sample["outcome"] = "harness_error"
                    status = status or 1
        summary = summarize(samples, wave_records)
        summary.update(status=status, error=error, cleanup_processes_confirmed=cleanup_ok, root_deletion_pending=True,
                       pure_harness_check=safety_check,
                       planned_attempts=27, attempted=sum(s["attempted"] for s in samples),
                       not_started=sum(not s["attempted"] for s in samples), planned_metadata_operations=32)
        try:
            emitted = 0
            for sample in samples:
                for row in sample["rows"]:
                    line = json.dumps(dict(type="metric", **row), separators=(",", ":"))
                    if emitted + len(line) < 32 * 1024**2:
                        print(line)
                        emitted += len(line)
                public = {k: sample[k] for k in ("id", "wave", "kind", "concurrency", "outcome", "attempted", "exit_code", "launch_us", "go_us", "observer_thresholds", "metric_dropped")}
                public.update({k: sample.get(k, 0) for k in
                               ("log_dropped_bytes", "parser_dropped_bytes", "parser_overlong_lines")})
                public["log_write_failed"] = sample.get("log_write_failed", False)
                attempts = len(sample.get("operations", {}))
                public.update(metadata_attempted=attempts if sample["kind"] == "metadata" else 0,
                              metadata_not_started=4-attempts if sample["kind"] == "metadata" else 0,
                              metadata_completed=len({r["detail"] for r in sample["rows"] if r["metric"] == "metadata_operation"}))
                public.update(local_reaped=any(r["metric"] == "controller_reaped" and r["status"] == "ok" for r in sample["rows"]),
                              native_termination="unknown" if sample["kind"] != "metadata" else "not_applicable")
                public["stop_evidence"] = sample.get("stop_evidence")
                public["metadata_operations"] = [dict(op) for _,op in sorted(sample.get("operations",{}).items())]
                public["metadata_late_returns"] = sum(op.get("end_us",op["start_us"])-op["start_us"]>15_000_000 for op in sample.get("operations",{}).values())
                print(json.dumps(dict(type="sample", **public), separators=(",", ":")))
            print(json.dumps(summary, separators=(",", ":")), flush=True)
        except (OSError, BrokenPipeError):
            status = status or 1
        finally:
            try:
                if cleanup_ok:
                    shutil.rmtree(root)  # ONLY this invocation's exact owned directory.
                    require(not root.exists(), "owned run-root cleanup failed")
                    try:
                        print(json.dumps({"type": "cleanup", "processes_finalized": True, "root_removed": True, "status": status}), flush=True)
                    except OSError:
                        status = status or 1
                else:
                    print(json.dumps({"type": "cleanup_failure", "retained_owned_root": str(root),
                        "reason": "original descendant identities not confirmed absent; verify/reap before exact-root deletion"}), file=sys.stderr, flush=True)
            except Exception:
                status = status or 1
                print(json.dumps({"type": "cleanup_failure", "retained_owned_root": str(root), "reason": "exact owned root deletion failed"}), file=sys.stderr, flush=True)
            finally:
                for sig, handler in previous.items():
                    signal.signal(sig, handler)
                tracker.close()
                os.close(lock)  # Parent owns lock removal; never unlink it here.
    return status


if __name__ == "__main__":
    sys.exit(main())
