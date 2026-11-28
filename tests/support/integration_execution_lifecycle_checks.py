"""Focused fixture/provenance checks. No candidate and no historical imports."""
import base64
import ast
from collections import Counter
import hashlib
import json
import math
from pathlib import Path
import re
import shlex
import subprocess
import tomllib
import unittest

ROOT = Path(__file__).resolve().parents[2]
DIRECTORY = ROOT / "tests/retirement/fixtures"
PIN = "a6ab8bfa27a069e21bb6126c1a40f453b5dae252"
MARKER = b"${LIFECYCLE_ROOT}"
HISTORICAL_INIT_PRODUCER = "/home/jdawson/.cache/agent-test-runs/lifecycle-owned.hUbbemv8/archive/bin/coven"
PROFILE_ROOTS = ("/expected-profile-root", "/expected-profile%root",
                 "/expected-profile'root", "/expected-profile\\root")


def init_manifest_profile(raw, workspace):
    """Independent a6 native profile; inputs are historical expected bytes only."""
    expected = raw.decode("utf-8")
    manifest = tomllib.loads(expected)
    assert manifest["vars"]["COVEN_DIR"] == str(workspace)
    assert len(manifest["sessions"]) == 1
    windows = manifest["sessions"][0]["windows"]
    assert [window["name"] for window in windows] == ["orchestrator", "agent-worker", "agent-other"]
    assert expected.count(HISTORICAL_INIT_PRODUCER) == 2

    def patch(old, new):
        nonlocal expected
        quoted = lambda text: json.dumps(text, ensure_ascii=False).replace("\x7f", "\\u007f")
        old_line = "command = " + quoted(old)
        assert expected.count(old_line) == 1
        expected = expected.replace(old_line, "command = " + quoted(new), 1)

    panes = windows[0]["panes"]
    assert [pane["title"] for pane in panes] == ["dashboard", "events", "messages", "shell"]
    for name in ("events", "messages"):
        pane = next(pane for pane in panes if pane["title"] == name)
        assert pane["role"] == "monitor" and pane["dir"] == "${COVEN_DIR}"
        old = f"while true; do clear; {HISTORICAL_INIT_PRODUCER} {name}; sleep 2; done"
        assert pane["command"] == old
        patch(old, f"while true; do clear; coven {name}; sleep 2; done")
    for agent, window in zip(("worker", "other"), windows[1:], strict=True):
        assert len(window["panes"]) == 1
        pane = window["panes"][0]
        assert pane["title"] == agent and pane["dir"] == "${COVEN_DIR}"
        old = pane["command"]
        prefix = f"printf 'Agent: {agent}\\nPrompt: {workspace}/prompts/{agent}.md\\n'"
        assert old.startswith(prefix)
        tail = old[len(prefix):]
        assert tail.startswith("; ")
        if any(char in str(workspace) for char in "'%\\"):
            label = f"printf '%s\\n' {shlex.quote(f'Agent: {agent}')} {shlex.quote(f'Prompt: {workspace}/prompts/{agent}.md')}"
            patch(old, label + tail)
    return expected.encode("utf-8")


def sha(raw):
    return hashlib.sha256(raw).hexdigest()


def external_generation_slots(row, blobs):
    slots = list(row["external_metadata"])
    if row["code"] or row["argv"][:2] not in (["task", "add"], ["task", "assign"]):
        return slots
    assert not row["mutation"] and row["category"] == "workflow"
    assert not any(node["path"] == "state/task-authority.json" for node in row["before"])
    def data(phase, path):
        return blobs[next(node["blob"] for node in row[phase] if node["path"] == path)]
    before, after = data("before", "logs/events.jsonl"), data("after", "logs/events.jsonl")
    assert (not before or before.endswith(b"\n")) and after.startswith(before)
    appended = after[len(before):]
    assert appended.count(b"\n") == 1
    event, result = json.loads(appended), json.loads(blobs[row["stdout"]])
    assert event["type"] == ("task.created" if row["argv"][1] == "add" else "task.assigned")
    assert result["outcome"] == "committed" and result["warnings"] == []
    for name, phase in (("before_revision", "before"), ("after_revision", "after")):
        assert event[name] == result[name] == "tasks-sha256:" + sha(data(phase, "state/tasks.json"))
    task = next(task for task in json.loads(data("after", "state/tasks.json")) if task["id"] == row["argv"][3])
    assert result["task"] == task
    if row["argv"][1] == "add":
        assert event["task"] == task
    identity = event["mutation_id"]
    assert len(identity) == 36 and result["mutation_id"] == identity
    assert not any(identity in arg for arg in row["argv"])
    assert not any(identity.encode() in blobs[node["blob"]] for node in row["before"] if node["kind"] == "file")
    slots.append({"file": "logs/events.jsonl", "path": [before.count(b"\n"), "mutation_id"],
                  "historical": identity, "kind": "uuid-hyphenated"})
    return slots


def literal_bindings(row, external=None):
    result = {"strings": {}, "clock": None, "last_history": None,
              "task_clocks": {}, "file_clocks": {}}
    for slot in row["metadata_slots"] + (external if external is not None else row["external_metadata"]):
        if slot["kind"].startswith("uuid"):
            assert slot["historical"].startswith("0")
            result["strings"][slot["historical"]] = "f" + slot["historical"][1:]
        elif "file" not in slot:
            result["clock"] = (slot["historical"], "2001-02-03T04:05:06.123456+00:00")
        else:
            path = tuple(str(part) for part in slot["path"])
            result["file_clocks"][(slot["file"], path)] = "2001-02-03T04:05:06.123456+00:00"
            if slot["file"] == "state/tasks.json":
                result["task_clocks"][path[-1]] = "2001-02-03T04:05:06.123456+00:00"
        if "file" not in slot and slot["path"][:1] == ["history"]:
            result["last_history"] = slot["path"][1]
    return result


def rewrite_model(raw, output, file, row, bindings=None):
    """Independent strict stdlib validation plus byte-preserving string spans."""
    bindings = bindings or literal_bindings({"metadata_slots": [], "external_metadata": []})

    def replace(text):
        for old, new in sorted(bindings["strings"].items()):
            text = text.replace(old, new)
        return text

    jsonl = file.endswith(".jsonl")
    document = output or file.endswith((".json", ".frame", "/control-v1.bytes", "/baseline.tasks.bytes"))
    poison = file in ("coven.json", "state/tasks.json", "state/agents.json") and raw == b"poisoned source\xff"
    if poison or not (document or jsonl):
        try:
            return replace(raw.decode("utf-8")).encode("utf-8")
        except UnicodeError:
            return raw

    def fail(offset, message):
        raise ValueError(f"rewrite row {row} file {file!r} offset {offset}/{len(raw)}: {message}; "
                         f"context {raw[max(0, offset-60):offset+100]!r}")

    def pairs(items):
        value = {}
        for key, child in items:
            if key in value:
                raise ValueError("duplicate JSON object key")
            value[key] = child
        return value

    def finite(token):
        if not math.isfinite(float(token)):
            raise ValueError("nonfinite JSON number")
        return token

    def constant(token):
        raise ValueError("invalid JSON literal")

    decoder = json.JSONDecoder(parse_int=str, parse_float=finite, parse_constant=constant,
                               object_pairs_hook=pairs)
    primitive = re.compile(r"-?(?:0|[1-9][0-9]*)(?:\.[0-9]+)?(?:[eE][+-]?[0-9]+)?|null|true|false")
    ws = re.compile(r"[ \t\r\n]*")
    parts = raw.split(b"\n") if jsonl else [raw]
    if jsonl:
        parts = [part + b"\n" for part in parts[:-1]] + ([parts[-1]] if parts[-1] else [])
    result = bytearray()
    base = 0
    for index, physical in enumerate(parts):
        try:
            text = physical.decode("utf-8")
            start = ws.match(text).end()
            _, end = decoder.raw_decode(text, start)
        except json.JSONDecodeError as error:
            fail(base + len(text[:error.pos].encode()), str(error))
        except (ValueError, UnicodeError) as error:
            fail(base, str(error))
        end = ws.match(text, end).end()
        if end != len(text):
            fail(base + len(text[:end].encode()), "trailing bytes after single JSON value")
        chunks = []

        def space(pos):
            end = ws.match(text, pos).end()
            chunks.append(text[pos:end])
            return end

        def string(pos):
            value, end = json.decoder.scanstring(text, pos + 1, True)
            try:
                value.encode("utf-8")
            except UnicodeError as error:
                fail(base + len(text[:pos].encode()), str(error))
            return value, end

        def visit(pos, path):
            if len(path) > 65:
                fail(base + len(text[:pos].encode()), "JSON nesting exceeds fixture profile")
            pos = space(pos)
            char = text[pos]
            if char in "{[":
                close = "}" if char == "{" else "]"
                chunks.append(char)
                pos = space(pos + 1)
                child_index = 0
                while text[pos] != close:
                    if char == "{":
                        key, end = string(pos)
                        chunks.append(text[pos:end])
                        pos = space(end)
                        chunks.append(":")
                        pos = visit(pos + 1, path + (key,))
                    else:
                        pos = visit(pos, path + (str(child_index),))
                        child_index += 1
                    pos = space(pos)
                    if text[pos] != ",":
                        break
                    chunks.append(",")
                    pos = space(pos + 1)
                chunks.append(close)
                return pos + 1
            if char == '"':
                old, end = string(pos)
                new = replace(old)
                key = path[-1] if path else ""
                current = (file == "state/execution/control.json" and len(path) > 1
                           and path[0] == "history" and path[1] == str(bindings["last_history"]))
                if key in ("enrolled_at", "prepared_at", "cancelled_at", "proposed_at", "decided_at") and (output or current):
                    if bindings["clock"] and old == bindings["clock"][0]:
                        new = bindings["clock"][1]
                if output and key in bindings["task_clocks"]:
                    new = bindings["task_clocks"][key]
                new = bindings["file_clocks"].get((file, path), new)
                if key in ("text", "reason", "operator") and new != old:
                    fail(base + len(text[:pos].encode()), "operator text is never metadata")
                chunks.append(text[pos:end] if new == old else json.dumps(new, ensure_ascii=output))
                return end
            token = primitive.match(text, pos)
            assert token is not None  # The independent decoder already checked grammar.
            chunks.append(token[0])
            return token.end()

        end = space(visit(0, (str(index),) if jsonl else ()))
        assert end == len(text)
        result.extend("".join(chunks).encode("utf-8"))
        base += len(physical)
    return bytes(result)


def rewrite_records(corpus, proof, blobs):
    empty = literal_bindings({"metadata_slots": [], "external_metadata": []})
    for row in corpus["cases"]:
        binding = literal_bindings(row, external_generation_slots(row, blobs))
        for phase in ("before", "after"):
            for node in row[phase]:
                if node["kind"] == "file":
                    yield f'{row["id"]}:{phase}', node["path"], blobs[node["blob"]], False, binding, node["blob"]
        for index, arg in enumerate(row["argv"]):
            yield f'{row["id"]}:request', f"argv/{index}", arg.encode(), False, binding, None
        for selected in row["selected"]:
            if selected["blob"]:
                yield f'{row["id"]}:input', selected["path"], blobs[selected["blob"]], False, binding, selected["blob"]
        for stream in ("stdout", "stderr"):
            output = stream == "stdout" and row["code"] == 0 and row["argv"][0] != "init"
            yield f'{row["id"]}:response', stream, blobs[row[stream]], output, binding, row[stream]
    growth = corpus["growth"]
    for phase in ("before", "after"):
        for node in growth[phase]:
            if node["kind"] == "file":
                yield f"growth:{phase}", node["path"], blobs[node["blob"]], False, empty, node["blob"]
    for index, arg in enumerate(growth["argv"]):
        yield "growth:request", f"argv/{index}", arg.encode(), False, empty, None
    yield "growth:input", "growth-intent.json", blobs[growth["intent"]], False, empty, growth["intent"]
    for stream in ("stdout", "stderr"):
        yield "growth:response", stream, blobs[growth[stream]], stream == "stdout", empty, growth[stream]
    races = corpus["races"]
    for node in races["template"]:
        if node["kind"] == "file":
            yield "races:template", node["path"], blobs[node["blob"]], False, empty, node["blob"]
    yield "races:input", "race-graph.json", blobs[races["document"]], False, empty, races["document"]
    yield "races:request", "argv/revision", races["revision"].encode(), False, empty, None
    yield "summary", "summary.json", blobs[corpus["summary_stdout"]], False, empty, corpus["summary_stdout"]
    human = {row["stdout"] for row in corpus["cases"] if row["argv"][0] == "init"}
    for repeat_index, repeat in enumerate(proof["raw_bindings"]):
        for index, observation in enumerate(repeat["protocol"]):
            for stream in ("stdout", "stderr"):
                key = observation[stream]
                output = stream == "stdout" and observation["code"] == 0 and key not in human
                yield f"protocol/{repeat_index}/{index}", stream, blobs[key], output, empty, key


class LifecycleCaptureChecks(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.raw = (DIRECTORY / "integration_execution_lifecycle.json").read_bytes()
        cls.corpus = json.loads(cls.raw)
        cls.proof = json.loads((DIRECTORY / "integration_execution_lifecycle_provenance.json").read_bytes())
        cls.inventory_raw = (DIRECTORY / "integration_execution_inventory.json").read_bytes()
        cls.inventory = json.loads(cls.inventory_raw)
        cls.original = next(item for item in cls.inventory["captures"] if item["driver"] == "_execution_lifecycle_parity.py")["repeats"][0]
        cls.blobs = {}
        for key, recipe in cls.corpus["blobs"].items():
            raw = b"".join(base64.b64decode(part["literal"]) if "literal" in part else
                           base64.b64decode(part["repeat"]) * part["count"] for part in recipe["segments"])
            assert len(raw) == recipe["bytes"] and sha(raw) == key
            cls.blobs[key] = raw

    def test_independent_source_proof(self):
        proof = self.proof
        self.assertEqual(proof["historical_commit"], PIN)
        self.assertEqual(proof["corpus_sha256"], sha(self.raw))
        self.assertEqual(proof["inventory_sha256"], sha(self.inventory_raw))
        self.assertEqual(proof["source_sha256"], self.inventory["source_sha256"])
        self.assertEqual(proof["capture_tool_sha256"], sha((ROOT / "tools/freeze_integration_lifecycle.py").read_bytes()))
        self.assertTrue(proof["complete_capture_byte_equal"])
        self.assertEqual(proof["repeats"], 2)
        self.assertEqual(sum(p.startswith("runner/") and p.endswith(".py") for p in proof["source_sha256"]), 25)
        self.assertIn("3.14.8", proof["interpreter"])

    def test_original_ordered_calls_and_140_accounting(self):
        rows = self.corpus["cases"]
        self.assertEqual(len(rows), 127)
        self.assertEqual(self.corpus["summary"], self.original["summary"])
        self.assertEqual(sha(self.blobs[self.corpus["summary_stdout"]]), self.original["summary_stdout_sha256"])
        counts = Counter(row["category"] for row in rows)
        counts.update({"fresh-intent": 1, "fresh-graph": 1, "refusals": 1, "growth-headroom": 1,
                       "oracle-process-races": 6, "oracle_read_before_mutator": 2, "oracle-growth-characterization": 1})
        self.assertEqual(counts, self.corpus["summary"]["categories"])
        self.assertEqual(sum(counts.values()), 140)
        for index, (row, original) in enumerate(zip(rows, self.original["calls"], strict=True), 1):
            self.assertEqual(row["id"], f"{index:03}")
            self.assertEqual(row["id"], self.proof["case_ids"][index - 1])
            self.assertEqual(row["category"], original["category"])
            self.assertEqual(row["code"], original["code"])
            self.assertEqual(row["mutation"], original["mutation"])
            self.assertEqual(row["caller"], {key: original["caller"][key] for key in ("function", "line")})
            argv = [arg if isinstance(arg, str) else "${LIFECYCLE_ROOT}" + ("/" + arg["relative"] if arg["relative"] else "") for arg in original["args"]]
            self.assertEqual(row["argv"], argv)

    def test_literal_raw_hashes_survive_root_binding(self):
        for repeat in self.proof["raw_bindings"]:
            root = repeat["root"].encode()
            self.assertEqual(set(repeat["blobs"]), set(self.blobs))
            for key, raw in self.blobs.items():
                self.assertEqual(sha(raw.replace(MARKER, root)), repeat["blobs"][key])
            for row, wanted in zip(self.corpus["cases"], repeat["stdout"], strict=True):
                self.assertEqual(sha(self.blobs[row["stdout"]].replace(MARKER, root)), wanted)

    def test_complete_trees_and_typed_dynamic_slots(self):
        for row in self.corpus["cases"]:
            for phase in ("before", "after"):
                paths = [node["path"] for node in row[phase]]
                self.assertEqual(len(paths), len(set(paths)))
                self.assertEqual(paths[0], ".")
                for node in row[phase]:
                    self.assertFalse(Path(node["path"]).is_absolute())
                    self.assertNotIn("..", Path(node["path"]).parts)
                    if node["kind"] == "file":
                        self.assertIn(node["blob"], self.blobs)
            nodes = {node["path"]: node for node in row["after"]}
            for slot in row["metadata_slots"] + row["external_metadata"]:
                path = slot.get("file", "state/execution/control.json")
                raw = self.blobs[nodes[path]["blob"]]
                value = [json.loads(line) for line in raw.splitlines()] if path.endswith(".jsonl") else json.loads(raw)
                for part in slot["path"]:
                    value = value[part]
                self.assertIs(type(value), str)
                self.assertEqual(value, slot["historical"])
                self.assertIn(slot["kind"], ("uuid", "uuid-hyphenated", "clock"))
                if slot["kind"] == "clock" and "file" not in slot:
                    self.assertIn(slot["path"][-1], ("enrolled_at", "prepared_at", "cancelled_at", "proposed_at", "decided_at"))
                    self.assertEqual(slot["path"][0], "history")

    def test_fixture_root_and_parent_order_need_no_implicit_directories(self):
        trees = [row[phase] for row in self.corpus["cases"] for phase in ("before", "after")]
        trees += [self.corpus["growth"][phase] for phase in ("before", "after")]
        trees += [self.corpus["races"]["template"]]
        for tree in trees:
            self.assertEqual(tree[0]["path"], ".")
            self.assertEqual(tree[0]["kind"], "directory")
            directories = set()
            for index, node in enumerate(tree):
                relative = Path(node["path"])
                if index:
                    self.assertIn(relative.parent, directories)
                else:
                    self.assertEqual(relative, Path("."))
                if node["kind"] == "directory":
                    directories.add(relative)

    def test_all_corpus_transform_walk(self):
        digest = hashlib.sha256()
        seen = set()
        count = 0
        human = []
        for row, file, raw, output, binding, key in rewrite_records(self.corpus, self.proof, self.blobs):
            self.assertEqual(rewrite_model(raw, output, file, row), raw, (row, file))
            bound = rewrite_model(raw, output, file, row, binding)
            digest.update(row.encode() + b"\0" + file.encode() + b"\0" + bytes([output])
                          + len(bound).to_bytes(8, "little") + bound)
            count += 1
            if key:
                seen.add(key)
            if row.endswith(":response") and file == "stdout" and raw.startswith(b"[INFO]"):
                human.append(row)
                self.assertFalse(output)
                self.assertEqual(bound, raw)
        self.assertEqual(seen, set(self.blobs), "every literal blob must have a declared transform contract")
        self.assertEqual(human, ["001:response", "036:response", "098:response", "119:response"])
        self.assertEqual(count, 7664)
        self.assertEqual(digest.hexdigest(), "77699a52638112cc69c8f2eda3297bdeef4997660bbe6c2b3c45fc475e6e81f6")

    def test_pinned_ast_generation_seams_and_missing_mutation_uuid_slots(self):
        sources = {}
        for path in ("runner/coven.py", "tests/_execution_lifecycle_parity.py"):
            raw = subprocess.check_output(["git", "show", f"{PIN}:{path}"], cwd=ROOT)
            self.assertEqual(sha(raw), self.proof["source_sha256"][path])
            sources[path] = ast.parse(raw)
        functions = {node.name: node for node in sources["runner/coven.py"].body if isinstance(node, ast.FunctionDef)}
        mutate = functions["mutate_tasks"]
        assignment = next(node for node in ast.walk(mutate) if isinstance(node, ast.Assign)
                          and any(isinstance(target, ast.Name) and target.id == "mutation_id" for target in node.targets))
        self.assertEqual(ast.unparse(assignment.value), "str(uuid.uuid4())")
        for name in ("event_payload", "result"):
            value = next(node.value for node in ast.walk(mutate) if isinstance(node, ast.Assign)
                         and any(isinstance(target, ast.Name) and target.id == name for target in node.targets))
            copied = next(value for key, value in zip(value.keys, value.values)
                          if isinstance(key, ast.Constant) and key.value == "mutation_id")
            self.assertEqual(ast.unparse(copied), "mutation_id")
        event = next(node.value for node in ast.walk(functions["append_event"])
                     if isinstance(node, ast.Assign) and any(isinstance(t, ast.Name) and t.id == "event" for t in node.targets))
        fields = {key.value: ast.unparse(value) for key, value in zip(event.keys, event.values) if isinstance(key, ast.Constant)}
        self.assertEqual(fields["event_id"], "str(uuid.uuid4())")
        self.assertEqual(fields["ts"], "now()")
        self.assertEqual(ast.unparse(functions["now"].body[0].value), "datetime.now(timezone.utc).isoformat()")
        harness = {node.name: node for node in sources["tests/_execution_lifecycle_parity.py"].body if isinstance(node, ast.FunctionDef)}
        patches = [node for node in ast.walk(harness["python_cli"]) if isinstance(node, ast.Call)
                   and ast.unparse(node.func) == "patch.object"]
        self.assertTrue(any(ast.unparse(node.args[0]) == "v1.uuid" and ast.literal_eval(node.args[1]) == "uuid4" for node in patches))
        rows = [row for row in self.corpus["cases"] if len(external_generation_slots(row, self.blobs)) > len(row["external_metadata"])]
        self.assertEqual([row["id"] for row in rows], ["002", "019", "037", "038", "099", "120"])
        for row in rows:
            slot = external_generation_slots(row, self.blobs)[-1]
            self.assertEqual(slot["kind"], "uuid-hyphenated")
            self.assertEqual(slot["path"][-1], "mutation_id")
            self.assertEqual(slot["historical"][14], "0", "fixed metadata capture is not a v4-selector condition")

    def test_all_mutating_route_generation_paths_against_pinned_entropy_seam(self):
        paths = ("runner/task_attempts.py", "runner/execution_v2.py", "runner/task_ledger.py",
                 "tests/_execution_lifecycle_parity.py")
        trees = {}
        for path in paths:
            raw = subprocess.check_output(["git", "show", f"{PIN}:{path}"], cwd=ROOT)
            self.assertEqual(sha(raw), self.proof["source_sha256"][path])
            trees[path] = ast.parse(raw)
        harness = next(node for node in trees[paths[-1]].body if isinstance(node, ast.FunctionDef) and node.name == "operation_entropy")
        entropy_keys = {node.slice.value for node in ast.walk(harness)
                        if isinstance(node, ast.Subscript) and isinstance(node.slice, ast.Constant)}
        self.assertTrue({"execution_authority_id", "snapshot_source_id", "upgrade_id", "enrollment_id",
                         "attempt_id", "cancel_id", "graph_id", "graph_revision", "decision_id",
                         "enrolled_at", "prepared_at", "cancelled_at", "proposed_at", "decided_at"} <= entropy_keys)
        # The ledger import route generates only these two identities, not a
        # receipt/status/revision binding. Its baseline hashes stay independent.
        imported = next(node for node in ast.walk(trees["runner/task_ledger.py"])
                        if isinstance(node, ast.FunctionDef) and node.name == "import_tasks")
        ids = next(node for node in ast.walk(imported) if isinstance(node, ast.Assign)
                   and any(isinstance(target, ast.Tuple) for target in node.targets))
        self.assertEqual(ast.unparse(ids.targets[0]), "(wid, eid)")
        self.assertEqual([ast.unparse(item) for item in ids.value.elts], ["uuid.uuid4().hex", "uuid.uuid4().hex"])
        operations = set()
        for row in self.corpus["cases"]:
            if row["code"] or not row["mutation"] or not row["metadata_slots"]:
                continue
            control = json.loads(self.blobs[next(node["blob"] for node in row["after"] if node["path"] == "state/execution/control.json")])
            entry = control["history"][-1]
            operation, effect = entry["binding"]["operation"], entry["effect"]
            operations.add(operation)
            ids, clock = [], None
            if operation == "enable":
                ids = [control["execution_authority_id"], control["snapshot_source_id"]]
            elif operation == "upgrade":
                ids = [control["upgrade"]["upgrade_id"]]
            elif operation == "enroll":
                item = effect["enrollment"]
                ids = [item["enrollment_id"]] if item["binding_number"] == 1 else []
                clock = item["enrolled_at"]
            elif operation in ("prepare", "prepare_graph"):
                ids, clock = [effect["prepared"]["attempt_id"]], effect["prepared"]["prepared_at"]
            elif operation == "cancel":
                ids, clock = [effect["cancel_id"]], effect["cancelled_at"]
            elif operation == "graph_propose":
                item = effect["manifest"]
                ids = ([item["graph_id"]] if item["predecessor"] is None else []) + [item["graph_revision"]]
                clock = item["proposed_at"]
            elif operation == "graph_decide":
                ids, clock = [effect["decision"]["decision_id"]], effect["decision"]["decided_at"]
            self.assertEqual(set(row["entropy"][0]), set(ids), row["id"])
            self.assertEqual(row["entropy"][1], clock, row["id"])
            self.assertEqual({slot["historical"] for slot in row["metadata_slots"] if slot["kind"] == "uuid"}, set(ids))
            self.assertEqual({slot["historical"] for slot in row["metadata_slots"] if slot["kind"] == "clock"}, {clock} if clock else set())
            for identity in ids:
                self.assertFalse(any(identity.encode() in self.blobs[node["blob"]] for node in row["before"] if node["kind"] == "file"))
        self.assertEqual(operations, {"enable", "enroll", "prepare", "prepare_graph", "upgrade", "graph_propose", "graph_decide", "cancel"})

    def test_strict_single_document_and_jsonl_grammar(self):
        for raw in (b"", b" ", b"[INFO] human output", b"{} {}", b"[1,]", b'{"x":1,}',
                    b'{"x":01}', b'{"x":-01}', b'{"x":1.}', b'{"x":1e+}', b'{"x":truefalse}',
                    b'{"x":NaN}', b'{"x":Infinity}', b"1e9999", b'{"x":"\\q"}',
                    b'{"x":"\xff"}', b'{"x":"\\ud800"}', b'"a\nb"', b"[]\v",
                    b'{"a":1,"\\u0061":2}'):
            with self.subTest(raw=raw), self.assertRaises(ValueError):
                rewrite_model(raw, False, "fixture.json", "grammar")
        for raw in (b"{} {}\n", b'{\n"x":1\n}\n', b"\n", b"{}\r{}"):
            with self.subTest(jsonl=raw), self.assertRaises(ValueError):
                rewrite_model(raw, False, "fixture.jsonl", "grammar")
        for raw in (b"", b"{}\n{}\n", b"{}\r\n[]"):
            self.assertEqual(rewrite_model(raw, False, "fixture.jsonl", "grammar"), raw)

    def test_numeric_spelling_and_utf8_survive_literal_binding(self):
        raw = b'{"id":"00000000000000000000000000000001","prepared_at":"2026-11-02T01:02:03.123456+00:00","numbers":[1237940039285380274899124225,-0.0,1.0000,1E+0002,-0],"operator":"\xce\xbb"}'
        self.assertEqual(rewrite_model(raw, True, "stdout", "literal"), raw)
        binding = {"strings": {"00000000000000000000000000000001": "f0000000000000000000000000000001"},
                   "clock": ("2026-11-02T01:02:03.123456+00:00", "2001-02-03T04:05:06.123456+00:00"),
                   "last_history": None, "task_clocks": {}, "file_clocks": {}}
        expected = raw.replace(b'"00000000000000000000000000000001"', b'"f0000000000000000000000000000001"')
        expected = expected.replace(b'"2026-11-02T01:02:03.123456+00:00"', b'"2001-02-03T04:05:06.123456+00:00"')
        self.assertEqual(rewrite_model(raw, True, "stdout", "literal", binding), expected)

    def test_current_operation_clock_never_rebinds_retained_v1_backups(self):
        row = self.corpus["cases"][47]
        self.assertEqual(row["id"], "048")
        binding = literal_bindings(row, external_generation_slots(row, self.blobs))
        self.assertIsNotNone(binding["clock"])
        backups = [node for node in row["after"] if node["path"].endswith("/control-v1.bytes")]
        self.assertTrue(backups)
        for node in backups:
            raw = self.blobs[node["blob"]]
            self.assertEqual(rewrite_model(raw, False, node["path"], row["id"], binding), raw)

    def test_transform_diagnostics_include_bounded_global_offsets(self):
        raw = b'{"x":1}' + b" " * 1000 + b"{}"
        with self.assertRaises(ValueError) as failure:
            rewrite_model(raw, False, "state/execution/control.json", "008")
        diagnostic = str(failure.exception)
        self.assertIn("row 008", diagnostic)
        self.assertIn("state/execution/control.json", diagnostic)
        self.assertIn("offset 1007/1009", diagnostic)
        self.assertLess(len(diagnostic), 500)
        with self.assertRaisesRegex(ValueError, "offset 6/8"):
            rewrite_model(b"{}\n{} {}", False, "events.jsonl", "008")

    def test_utf8_canonical_preimages_and_ascii_presentation_are_distinct(self):
        # Standard-library reference and literal bytes, never the production codec.
        value = {"big": 2**90 + 1, "float": 1.0, "negative_zero": -0.0,
                 "text": "\u03bb", "\u03bb": True}
        preimage = b'{"big":1237940039285380274899124225,"float":1.0,"negative_zero":-0.0,"text":"\xce\xbb","\xce\xbb":true}'
        canonical = lambda value: json.dumps(value, ensure_ascii=False, sort_keys=True,
                                             separators=(",", ":"), allow_nan=False).encode("utf-8")
        self.assertEqual(canonical(value), preimage)
        self.assertEqual(sha(preimage), "99c998a4e9e037fc94058e349e1c25753f3d715796b52041bb62149ed1a20560")
        self.assertEqual(sha(b"coven-task-graph-manifest-v1\0" + preimage),
                         "8400829f1f70f0f418c7300a1de01389de18fd418dd7a8f33bf9373ae818b227")
        self.assertNotEqual(json.dumps(value, ensure_ascii=True, sort_keys=True,
                                       separators=(",", ":")).encode("ascii"), preimage)
        row = self.corpus["cases"][7]
        self.assertEqual(row["id"], "008")
        raw = self.blobs[next(node["blob"] for node in row["after"] if node["path"] == "state/execution/control.json")]
        self.assertEqual(canonical(json.loads(raw)), raw.removesuffix(b"\n"))
        self.assertIn(b"\xce\xbb", raw)
        self.assertEqual(sha(canonical(json.loads(raw))), "7c4b7090428b887634c942599b765d973976a36b64dd4e666fe68d57253e123a")
        row = self.corpus["cases"][47]
        self.assertEqual(row["id"], "048")
        result = json.loads(self.blobs[row["stdout"]])["result"]
        preimage = canonical(result["manifest"])
        self.assertEqual(len(preimage), 1682)
        self.assertIn(b"\xce\xbb", preimage)
        self.assertEqual(sha(b"coven-task-graph-manifest-v1\0" + preimage),
                         "58c74b38b1f4671e687f5ab611f8ccc3ad10f229524f9320094a0df42e217e07")
        self.assertEqual(result["graph_digest"], "task-graph-manifest-v1:58c74b38b1f4671e687f5ab611f8ccc3ad10f229524f9320094a0df42e217e07")

    def test_import_directory_mode_disposition_has_exact_historical_scope(self):
        row = self.corpus["cases"][27]
        self.assertEqual(row["id"], "028")
        self.assertEqual(row["argv"][:2], ["state", "import-tasks"])
        self.assertEqual(row["code"], 0)
        epoch = next(slot["historical"] for slot in row["external_metadata"]
                     if slot["file"] == "state/task-authority.json" and slot["path"] == ["epoch_id"])
        before = {node["path"] for node in row["before"]}
        new = {node["path"]: node["mode"] for node in row["after"]
               if node["kind"] == "directory" and node["path"].startswith("state/task-ledger")
               and node["path"] not in before}
        self.assertEqual(new, {"state/task-ledger": 0o755, f"state/task-ledger/{epoch}": 0o755,
                               f"state/task-ledger/{epoch}/frames": 0o755})

    def test_generated_init_profile_full_target_matrix(self):
        self.assertEqual(self.proof["source_sha256"]["src/init.rs"],
                         "c19f3d4c66626104d27492fcba457a160e5558ad3c1538c98ff93952d0bc37e2")
        self.assertEqual(self.proof["source_sha256"]["src/workspace_assets.rs"],
                         "2c7a8a23175fc92032e3c6b42247e989117ba85e5b076a39e6c95ed0c0f225fc")
        rows = [row for row in self.corpus["cases"] if row["argv"][0] == "init"]
        self.assertEqual([row["id"] for row in rows], ["001", "036", "098", "119"])
        proof = bytearray()
        for row in rows:
            self.assertFalse(any(node["path"] == "tmux/coven.toml" for node in row["before"]))
            self.assertNotIn(HISTORICAL_INIT_PRODUCER.encode(), self.blobs[row["stdout"]])
            targeted = [node["path"] for node in row["after"] if node["kind"] == "file"
                        and HISTORICAL_INIT_PRODUCER.encode() in self.blobs[node["blob"]]]
            self.assertEqual(targeted, ["tmux/coven.toml"])
            captured = self.blobs[next(node["blob"] for node in row["after"] if node["path"] == "tmux/coven.toml")]
            for root in PROFILE_ROOTS:
                escaped = json.dumps(root, ensure_ascii=False)[1:-1].encode()
                historical = captured.replace(MARKER, escaped)
                expected = init_manifest_profile(historical, Path(root) / row["workspace"])
                before = tomllib.loads(historical.decode())
                after = tomllib.loads(expected.decode())
                for wi, window in enumerate(before["sessions"][0]["windows"]):
                    for pi, pane in enumerate(window["panes"]):
                        changed = after["sessions"][0]["windows"][wi]["panes"][pi]["command"]
                        if wi == 0 and pane["title"] in ("events", "messages"):
                            self.assertEqual(changed, pane["command"].replace(HISTORICAL_INIT_PRODUCER, "coven", 1))
                        elif wi and root != PROFILE_ROOTS[0]:
                            self.assertEqual(changed.split("; ", 1)[1], pane["command"].split("; ", 1)[1])
                            self.assertTrue(changed.startswith("printf '%s\\n' "))
                        else:
                            self.assertEqual(changed, pane["command"])
                        after["sessions"][0]["windows"][wi]["panes"][pi]["command"] = pane["command"]
                self.assertEqual(after, before, "all non-command manifest fields must remain literal")
                proof.extend(row["id"].encode() + b"\0" + root.encode() + b"\0" + expected + b"\0")
                for invalid in (
                    historical.replace(b" events; sleep 2; done", b" events; sleep 3; done"),
                    historical.replace(HISTORICAL_INIT_PRODUCER.encode(), b"/unrelated/operator-command"),
                ):
                    with self.assertRaises(AssertionError):
                        init_manifest_profile(invalid, Path(root) / row["workspace"])
        self.assertEqual(sha(proof), "c93a7aa34ecf178abf52fd5515924eca0ffbd0704e71118bd4181bdea07c8a16")

    def test_profile_and_real_races_are_not_frozen_results(self):
        growth = self.corpus["growth"]
        self.assertEqual(growth["code"], 0)
        self.assertEqual(json.loads(self.blobs[growth["stdout"]])["result"]["state"], "prepared")
        self.assertFalse(self.blobs[growth["stderr"]])
        self.assertEqual(json.loads(self.blobs[growth["intent"]])["task_id"], "zeta")
        races = self.corpus["races"]
        self.assertEqual(set(races), {"template", "document", "revision", "scenarios"})
        self.assertEqual(races["scenarios"], ["CAS", "same-key", "key-conflict", "assignment", "import", "proposal"])
        native = (ROOT / "tests/support/integration_execution_lifecycle.rs").read_text()
        self.assertNotIn('Command::new("python', native)
        self.assertIn("unsupported_execution_escape_capacity", native)
        parent = (ROOT / "tests/execution_lifecycle.rs").read_text()
        self.assertIn("fn temporary_python_execution_lifecycle_cli_parity()", parent)
        self.assertIn("#[cfg(unix)]", parent)
        self.assertIn("integration_execution_lifecycle::run_parent()", parent)


if __name__ == "__main__":
    unittest.main()
