"""Focused process capture integrity/protocol checks. No Cargo/native goldens."""
import argparse
import ast
import base64
from collections import Counter
import importlib.util
import json
from pathlib import Path
import re
import sys

PROJECT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location("process_capture", PROJECT / "tools/freeze_integration_observation_process.py")
CAPTURE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(CAPTURE)


def check(corpus, proof):
    assert corpus["historical_commit"] == proof["historical_commit"] == CAPTURE.PIN
    assert corpus["source_sha256"] == proof["source_sha256"]
    assert len(proof["source_sha256"]) == 37
    assert sum(name.startswith("runner/") for name in proof["source_sha256"]) == 25
    assert proof["capture_tool_sha256"] == CAPTURE.sha(Path(SPEC.origin).read_bytes())
    assert proof["rows"] == len(corpus["rows"]) == 141
    assert proof["git_setup_calls"] == len(corpus["git_calls"]) == 37
    assert proof["producer_calls"] == sum(len(row["calls"]) for row in corpus["rows"]) == 99
    assert len(set(proof["scenario_ids"])) == 141
    assert proof["repeat_equivalent"] is True
    assert proof["interpreter"]["isolated"] is True and proof["interpreter"]["bytecode"] is False
    counts = Counter()
    for index, row in enumerate(corpus["rows"], 1):
        assert row["id"] == proof["row_ids"][index-1] == f"process-{index:03}"
        assert row["scenario"] == proof["scenario_ids"][index-1]
        assert CAPTURE.sha(CAPTURE.encoded(row)) == proof["row_sha256"][row["id"]]
        assert row["counted"] == (row["category"] != "native_init")
        assert Path(row["cwd"]).is_relative_to(corpus["captured_root"])
        if row["counted"]:
            counts[row["category"]] += 1
        assert row["before"] in corpus["trees"] and row["after"] in corpus["trees"]
        out, err = (CAPTURE.expand(corpus, row[key]) for key in ("stdout", "stderr"))
        assert b"PRIVATE_NATIVE_TRANSCRIPT" not in out + err
        if out.startswith(b"{"):
            report = json.loads(out)
            assert report.get("authorization") == "none"
            if row["argv"][0] == "observe":
                assert report["dispatchable"] is False
                assert report["native_lifecycle"] == report["job_completion"] == "unestablished"
                assert report["runtime_fact_freshness"] == "unknown"
        if row["expected_calls"] is not None:
            assert [call["argv"] for call in row["calls"]] == row["expected_calls"]
        for call in row["calls"]:
            assert set(call) == {"argv", "cwd", "environment", "stdin_bytes", "fds"}
            assert call["cwd"] == row["probe_cwd"] and call["stdin_bytes"] == 0
            assert call["environment"] == {key: value for key, value in row["env"].items()
                                          if key in {"PATH","HOME","SHELL","LANG","LC_ALL","TERM"}}
            assert len(call["fds"]) == 3
            assert all(".workspace.lock" not in name and "repository.json" not in name for name in call["fds"])
    assert sum(counts.values()) == 140
    counts["same_flock_cas_python"] += 2
    assert dict(counts) == corpus["historical_counts"] == proof["historical_counts"]
    counts["same_flock_cas_native"] += 2
    assert dict(counts) == proof["native_counts"] and sum(counts.values()) == 144
    assert len(corpus["historical_race_children"]) == 4
    for child in corpus["historical_race_children"]:
        assert child["argv"][3] == "--oracle-child"
        assert child["code"] in (0, 1)
        for key in ("stdout", "stderr"):
            CAPTURE.expand(corpus, child[key])
    previous = -1
    for index, call in enumerate(corpus["git_calls"], 1):
        assert call["id"] == f"git-{index:03}"
        assert previous <= call["at_row"] < 141
        previous = call["at_row"]
        assert Path(call["cwd"]).is_relative_to(corpus["captured_root"])
        assert call["before"] in corpus["trees"] and call["after"] in corpus["trees"]
        CAPTURE.expand(corpus, call["stdout"])
    assert sum(call["cwd"].endswith("/race-checkout") and call["argv"] == ["rev-parse", "HEAD"] for call in corpus["git_calls"]) == 1
    for identity in corpus["blobs"]:
        CAPTURE.expand(corpus, identity)
    for identity, node in corpus["nodes"].items():
        assert CAPTURE.sha(CAPTURE.encoded(node)) == identity
        assert node["kind"] in {"file", "compiled-producer", "directory", "symlink"}
        if node["kind"] == "file":
            assert len(CAPTURE.expand(corpus, node["blob"])) == node["size"]
        if node["kind"] == "compiled-producer":
            assert node["source"] == "tests/support/process_integrations_producer.rs"
            assert len(node["sha256"]) == 64
    for identity, entries in corpus["trees"].items():
        assert CAPTURE.sha(CAPTURE.encoded(entries)) == identity
        for name, node in entries.items():
            assert name and not Path(name).is_absolute() and ".." not in Path(name).parts
            assert node in corpus["nodes"]
    # Independent protocol recipe checks cover every valid raw authority image,
    # including compact, exactly 64 KiB and one byte over. No production encoder.
    formats = Counter()
    for node in corpus["nodes"].values():
        if node["kind"] != "file":
            continue
        raw = CAPTURE.expand(corpus, node["blob"])
        try:
            record = json.loads(raw)
        except (ValueError, UnicodeError):
            continue
        if not isinstance(record, dict) or record.get("kind") != "repository-registration":
            continue
        padding = len(raw) - len(raw.rstrip(b" "))
        if raw.rstrip(b" ").endswith(b"\n"):
            expected = (json.dumps(record, ensure_ascii=False, indent=2) + "\n").encode()
            formats["pretty"] += 1
        else:
            expected = json.dumps(record, separators=(",", ":")).encode()
            formats["compact"] += 1
        expected += b" " * padding
        assert raw == expected
        if len(raw) in (65536, 65537):
            formats[str(len(raw))] += 1
    assert formats["65536"] >= 2 and formats["65537"] >= 2
    print(f"verified 141 ordered CLI rows, 99 producer calls, 37 real Git setups, 144 native category counters; {len(corpus['trees'])} complete trees, {len(corpus['nodes'])} nodes, {len(corpus['blobs'])} literal byte recipes; authority formats {dict(formats)}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--historical-root", type=Path)
    args = parser.parse_args()
    assert sys.version_info[:3] == (3, 14, 8) and sys.flags.isolated and sys.dont_write_bytecode
    fixtures = PROJECT / "tests/retirement/fixtures"
    raw = (fixtures / "integration_observation_process.json").read_bytes()
    proof_raw = (fixtures / "integration_observation_process_provenance.json").read_bytes()
    corpus, proof = json.loads(raw), json.loads(proof_raw)
    assert CAPTURE.sha(raw) == proof["corpus_sha256"]
    driver = (PROJECT / "tests/support/integration_observation_process.rs").read_text()
    assert re.search(r'const PROOF_SHA: &str = "([0-9a-f]{64})";', driver).group(1) == CAPTURE.sha(proof_raw)
    counts = re.search(r'fn original_counts\(\).*?from_str\(\s*r#"(.*?)"#', driver, re.S).group(1)
    assert json.loads(counts) == proof["native_counts"]
    check(corpus, proof)
    assert CAPTURE.sha((PROJECT / "tests/test_djinn_observation.py").read_bytes()) == proof["source_sha256"]["tests/test_djinn_observation.py"]
    assert CAPTURE.sha((PROJECT / "tests/support/process_integrations_producer.rs").read_bytes()) == proof["source_sha256"]["tests/support/process_integrations_producer.rs"]
    for filename in (Path(SPEC.origin), Path(__file__)):
        ast.parse(filename.read_bytes(), filename=str(filename))
    if args.historical_root:
        assert CAPTURE.verify(PROJECT, args.historical_root.resolve(strict=True)) == proof["source_sha256"]
        print("explicit historical archive source pins verified before any historical import")


if __name__ == "__main__":
    main()
