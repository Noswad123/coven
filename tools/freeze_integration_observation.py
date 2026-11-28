#!/usr/bin/env python3
"""Capture only original integration fixture templates, NOT acceptance goldens.

Requires an explicit external git archive of PIN (exclude tracked *.pyc). All
historical inputs are verified before imports. No native output is an input.
The three Python acceptance parents remain necessary until their complete
scenario/effect/race corpora and native replay drivers are implemented.

Run with Python 3.14.8 -I -B, --historical-root ARCHIVE --output-root OWNED_RUN.
TMPDIR must be inside OWNED_RUN; the caller owns cleanup of that disk-backed run.
Outputs go only to stdout, so this tool cannot overwrite checked-in fixtures.
"""
import argparse
import hashlib
import importlib
import json
import os
from pathlib import Path
import signal
import stat
import subprocess
import sys

PIN = "a6ab8bfa27a069e21bb6126c1a40f453b5dae252"
INPUTS = (
    "tests/_group_observation_parity.py",
    "tests/_process_integrations_parity.py",
    "tests/_rust_parity.py",
    "tests/test_group_publisher.py",
    "tests/test_djinn_live_observation.py",
    "tests/test_djinn_observation.py",
    "tests/support/group_socket_fixture.rs",
    "tests/support/process_integrations_producer.rs",
    "tests/group_observation_workflow.rs",
    "tests/process_integrations.rs",
    "tests/native_parity.rs",
)
IDS = ("group-inventory-two", "djinn-live-busy", "djinn-persisted-observed")
FOLDER = "/integration-observation/selected-folder"


def digest(raw):
    return hashlib.sha256(raw).hexdigest()


def encoded(value):
    return (json.dumps(value, ensure_ascii=True, allow_nan=False,
                       sort_keys=True, indent=2) + "\n").encode()


def require(condition, message):
    if not condition:
        raise ValueError(message)


def verify(project, root):
    require(root != project and not root.is_relative_to(project)
            and not project.is_relative_to(root), "historical root must be outside checkout")
    require(not (root / ".git").exists(), "use a git archive, not a checkout/worktree")
    require(not list(root.rglob("*.pyc")), "archive must exclude all bytecode")
    git_env = {"PATH": "/usr/bin:/bin", "LC_ALL": "C", "HOME": "/dev/null",
               "GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": "/dev/null",
               "GIT_CONFIG_SYSTEM": "/dev/null", "GIT_OPTIONAL_LOCKS": "0"}

    def git(*args):
        return subprocess.check_output(["git", *args], cwd=project, env=git_env, timeout=10)

    runners = sorted(p for p in git("ls-tree", "-r", "--name-only", PIN, "runner")
                     .decode("ascii").splitlines() if p.endswith(".py"))
    require(len(runners) == 25, "expected all 25 historical runner sources")
    require(sorted(str(p.relative_to(root)) for p in (root / "runner").rglob("*.py"))
            == runners, "unexpected or missing historical runner source")
    pins = {}
    for name in sorted([*runners, *INPUTS]):
        path = root / name
        require(all(not p.is_symlink() for p in [path, *path.parents]),
                f"symlink in historical input: {name}")
        require(stat.S_ISREG(path.stat().st_mode), f"not a regular input: {name}")
        raw = git("show", f"{PIN}:{name}")
        require(path.read_bytes() == raw, f"historical input differs: {name}")
        pins[name] = digest(raw)
    return pins


def capture(root, pins):
    # Audit refusal is a safety fence, not a replacement producer/decoder.
    def audit(event, args):
        require(event not in {"subprocess.Popen", "os.system", "socket.__new__",
                              "sqlite3.connect", "urllib.Request"},
                f"fixture constructor attempted an external effect: {event}")
        if event == "open":
            mode, flags = args[1:3]
            require(not (isinstance(mode, str) and any(c in mode for c in "wax+"))
                    and not (flags & (os.O_WRONLY | os.O_RDWR | os.O_CREAT | os.O_TRUNC)),
                    "fixture constructor attempted a file write")

    sys.addaudithook(audit)
    sys.path[:0] = [str(root), str(root / "tests")]
    group = importlib.import_module("test_group_publisher")
    live = importlib.import_module("test_djinn_live_observation")
    persisted = importlib.import_module("test_djinn_observation")
    values = (group.inventory(2), live.native_fixture(), persisted.native_fixture(FOLDER))
    imported = {}
    for name, module in tuple(sys.modules.items()):
        if name == "runner" or name.startswith("runner.") or name.startswith("test_"):
            filename = getattr(module, "__file__", None)
            if filename is None:  # runner is a namespace package.
                continue
            relative = str(Path(filename).resolve(strict=True).relative_to(root))
            require(relative in pins, f"unpinned transitive fixture import: {name}")
            imported[relative] = pins[relative]
    rows = []
    for identity, value in zip(IDS, values, strict=True):
        raw = encoded(value)
        rows.append(dict(id=identity, template_utf8=raw.decode("ascii"),
                         template_sha256=digest(raw)))
    return encoded(dict(schema_version=1, kind="historical-fixture-templates-only",
                        acceptance_scenario_count=0, templates=rows,
                        imported_source_sha256=imported))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--historical-root", required=True, type=Path)
    parser.add_argument("--output-root", required=True, type=Path)
    parser.add_argument("--worker", action="store_true", help=argparse.SUPPRESS)
    args = parser.parse_args()
    require(sys.version_info[:3] == (3, 14, 8) and sys.flags.isolated
            and sys.dont_write_bytecode, "requires Python 3.14.8 -I -B")
    project = Path(__file__).resolve().parents[1]
    root = args.historical_root.resolve(strict=True)
    output = args.output_root.resolve(strict=True)
    cache = Path(os.environ.get("XDG_CACHE_HOME", str(Path.home() / ".cache")))
    require(output.is_relative_to((cache / "agent-test-runs").resolve(strict=True))
            and not output.is_relative_to(project), "output must be an owned cache run")
    require(Path(os.environ["TMPDIR"]).resolve(strict=True).is_relative_to(output),
            "TMPDIR must be inside owned output run")
    pins = verify(project, root)
    if args.worker:
        sys.stdout.buffer.write(capture(root, pins))
        return
    environment = dict(PATH="/usr/bin:/bin", LANG="C.UTF-8", LC_ALL="C.UTF-8",
                       TMPDIR=os.environ["TMPDIR"], HOME=str(Path.home()),
                       XDG_CACHE_HOME=str(cache))
    children = []

    def stop():
        for child in children:
            if child.poll() is None:
                os.killpg(child.pid, signal.SIGTERM)
                try:
                    child.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    os.killpg(child.pid, signal.SIGKILL)
                    child.wait()

    def interrupted(number, frame):
        raise SystemExit(128 + number)

    signal.signal(signal.SIGINT, interrupted)
    signal.signal(signal.SIGTERM, interrupted)
    repeats = []
    try:
        for _ in range(2):
            child = subprocess.Popen([sys.executable, "-I", "-B", str(Path(__file__).resolve()),
                                      "--historical-root", str(root), "--output-root", str(output),
                                      "--worker"], cwd=output, env=environment,
                                     stdout=subprocess.PIPE, start_new_session=True)
            children.append(child)
            raw, _ = child.communicate(timeout=30)
            require(child.returncode == 0, "historical template capture failed")
            repeats.append(raw)
    finally:
        stop()
    require(repeats[0] == repeats[1], "historical template captures differ")
    require(verify(project, root) == pins, "historical inputs changed during capture")
    corpus = repeats[0]
    data = json.loads(corpus)
    require([r["id"] for r in data["templates"]] == list(IDS), "template ID mismatch")
    proof = dict(schema_version=1, historical_commit=PIN, source_sha256=pins,
                 source_count=len(pins), runner_source_count=25,
                 capture_tool_sha256=digest(Path(__file__).read_bytes()),
                 interpreter=dict(version=sys.version, isolated=True, bytecode=False,
                                  sha256=digest(Path(sys.executable).read_bytes())),
                 corpus_sha256=digest(corpus), template_ids=list(IDS), template_count=3,
                 acceptance_scenario_count=0, repeat_capture_equal=True,
                 metadata_fixes=[], business_logic_patches=[],
                 dynamic_bindings=[dict(template_id=IDS[2], input=FOLDER,
                                        leaves=["selected_folder", "resolved_folder"],
                                        disposition="expected-side leaf binding only; not yet replayed")],
                 remaining="All three Python parents and their full scenario/effect/race matrices remain active and unconverted.")
    sys.stdout.buffer.write(encoded(dict(corpus=data, provenance=proof)))


if __name__ == "__main__":
    main()
