"""Static checks of the independent group workflow corpus; no legacy imports."""
import base64
import ast
import hashlib
import json
import subprocess
from pathlib import Path

root = Path(__file__).resolve().parents[1] / "retirement/fixtures"
raw = (root / "integration_observation_group.json").read_bytes()
corpus = json.loads(raw)
proof = json.loads((root / "integration_observation_group_provenance.json").read_bytes())
assert hashlib.sha256(raw).hexdigest() == proof["corpus_sha256"]
assert len(corpus["rows"]) == 108
assert len(corpus["rows"]) + len(corpus["processes"]) == proof["cli_invocations"] == 112
assert len(corpus["cases"]) == len(set(corpus["cases"])) == 79
assert len(corpus["sequential_cases"]) == 75 and corpus["sequential_rows"] == 103
assert len([p for p in proof["source_sha256"] if p.startswith("runner/")]) == 25
assert corpus["source_sha256"] == proof["source_sha256"]
assert hashlib.sha256((Path(__file__).resolve().parents[2] / "tools/freeze_integration_observation_group.py").read_bytes()).hexdigest() == proof["capture_tool_sha256"]
assert proof["interpreter_flags"] == {"isolated": True, "bytecode": False}
blobs = {}
for identity, recipe in corpus["blobs"].items():
    data = b"".join(base64.b64decode(p["literal"], validate=True) if "literal" in p
                    else bytes([p["byte"]]) * p["count"] for p in recipe["parts"])
    assert len(data) == recipe["length"] and hashlib.sha256(data).hexdigest() == identity
    blobs[identity] = data
for index, row in enumerate(corpus["rows"]):
    assert row["id"] == f"group-{index:03}"
    encoded = (json.dumps(row, sort_keys=True, ensure_ascii=True, separators=(",", ":")) + "\n").encode()
    assert hashlib.sha256(encoded).hexdigest() == proof["row_sha256"][index]
    for revision, protocol in row["revision_protocols"].items():
        assert revision.endswith(hashlib.sha256(b"coven.groups.content:v1\0" + blobs[protocol]).hexdigest())
assert sum(len(r["requests"]) for r in corpus["rows"][:103]) == corpus["sequential_requests"] == 113
assert sum(len(r["requests"]) for r in corpus["rows"]) + sum(len(p["requests"]) for p in corpus["processes"]) + 1 == corpus["socket_requests"] == proof["socket_requests"]
print(json.dumps(dict(cases=corpus["cases"], routes=corpus["route_calls"],
                      requests=corpus["socket_requests"], source_count=len(proof["source_sha256"])), indent=2))
assert corpus["cas_reserve_race"]["native"]["summary"] == corpus["cas_reserve_race"]["python"]["summary"]
# Read the pinned source as data, never import or execute a historical helper.
historical = subprocess.check_output(
    ["git", "show", f"{proof['historical_commit']}:tests/_group_observation_parity.py"],
    cwd=Path(__file__).resolve().parents[2], timeout=10)
assert hashlib.sha256(historical).hexdigest() == proof["source_sha256"]["tests/_group_observation_parity.py"]
source = historical.decode()
concurrency = next(node for node in ast.parse(source).body
                   if isinstance(node, ast.FunctionDef) and node.name == "concurrency")
finish = next(node for node in concurrency.body
              if isinstance(node, ast.FunctionDef) and node.name == "finish")
scenario = next(node for node in concurrency.body
                if isinstance(node, ast.With) and any(
                    isinstance(item.context_expr, ast.Call) and item.context_expr.args
                    and isinstance(item.context_expr.args[0], ast.Constant)
                    and item.context_expr.args[0].value == "native-live-horizon-same-evidence-loss-unknown-replay"
                    for item in node.items))
for scope in (finish, scenario):
    assert not any(isinstance(node, ast.Constant) and node.value == "diagnostics"
                   for node in ast.walk(scope)), "original live runtime scope checks diagnostics"
assertions = {ast.dump(node.test) for node in ast.walk(scenario) if isinstance(node, ast.Assert)}
for expression in (
        'report["completed_cycles"] == 5 and report["acknowledged"] == 10',
        'len(frames) == 10',
        'second["valid_until_unix_ms"] <= first["valid_until_unix_ms"]',
        'original["sampled_at_ms"] < params["valid_until_unix_ms"] <= original["sampled_at_ms"] + 3000',
        'params["text"] == "Review Team \\u00b7 Reviewer"',
        'params["ttl_ms"] == 6000 and "valid_until_unix_ms" not in params',
        'watermarks[terminal] == numbers[-1]'):
    assert ast.dump(ast.parse(expression, mode="eval").body) in assertions, expression
captured_live = json.loads(blobs[corpus["processes"][3]["stdout"]])
assert captured_live["diagnostics"] == ["live_source_unknown", "live_source_expired"]
assert captured_live["completed_cycles"] == 5 and captured_live["acknowledged"] == 10
print(f"pinned live scope: finish lines {finish.lineno}-{finish.end_lineno}; "
      f"scenario lines {scenario.lineno}-{scenario.end_lineno}; no diagnostic-array assertion")
print("all blob, row, protocol-preimage, manifest, process-reference and accounting checks passed")
