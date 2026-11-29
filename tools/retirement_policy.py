"""Hash-linked approval for source retirement, never original-method mapping credit."""

import hashlib
import json
from pathlib import Path
import re


POLICY = "tests/retirement/retirement_policy.json"
REGISTRY = "tests/retirement/historical_sources.json"
BASELINE_SHA256 = "64e1773dea51f5b4c9428ebbb64e1e0164bf372363fbca647495bdebaf3acde6"


def unique_object(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError(f"duplicate JSON key: {key}")
        result[key] = value
    return result


def repository_path(root, name):
    if (not isinstance(name, str) or not name or Path(name).is_absolute() or "\\" in name
            or any(part in ("", ".", "..") for part in name.split("/"))):
        raise ValueError(f"unsafe repository reference: {name}")
    path = root
    for part in Path(name).parts:
        path /= part
        if path.is_symlink():
            raise ValueError(f"aliased repository reference: {name}")
    return path


def pinned_bytes(root, reference):
    if (not isinstance(reference, dict) or set(reference) != {"path", "sha256"}
            or not isinstance(reference["sha256"], str)
            or not re.fullmatch(r"[0-9a-f]{64}", reference["sha256"])):
        raise ValueError("invalid pinned evidence reference")
    data = repository_path(root, reference["path"]).read_bytes()
    if hashlib.sha256(data).hexdigest() != reference["sha256"]:
        raise ValueError(f"pinned evidence digest mismatch: {reference['path']}")
    return data


def original_ids(manifest):
    return sorted(f"python::{entry['path']}::{cls}::{method}"
                  for entry in manifest["files"] for cls, names in entry["classes"].items() for method in names)


def absent_path(root, name):
    path = repository_path(root, name)
    if path.exists():
        raise ValueError(f"retired path exists: {name}")
    for parent in path.parents:
        if parent == root:
            break
        if parent.exists() and not parent.is_dir():
            raise ValueError(f"unsafe retired path ancestor: {name}")


def policy_payload_sha256(policy):
    payload = {key: value for key, value in policy.items() if key != "review"}
    return hashlib.sha256(json.dumps(payload, sort_keys=True, ensure_ascii=True, allow_nan=False,
                                     separators=(",", ":")).encode()).hexdigest()


def assertion_sources(root, names):
    """Lexical local Rust assertion-helper closure, not a production dependency graph."""
    from retirement_coverage import rust_tokens
    roots = set(names)
    seen, pending = set(), list(roots)
    while pending:
        name = pending.pop()
        if name in seen:
            continue
        seen.add(name)
        source = repository_path(root, name).read_text(encoding="utf-8")
        code, _ = rust_tokens(source)
        masked, _ = rust_tokens(source, mask_strings=True)
        parent = Path(name).parent
        references = []
        inline_modules = []
        for module in re.finditer(r"\bmod\s+(\w+)\s*\{", masked):
            end, depth = module.end(), 1
            while depth and end < len(masked):
                depth += (masked[end] == "{") - (masked[end] == "}")
                end += 1
            inline_modules.append((module.start(), end, module[1]))
        ranges = []
        if name in roots and name.startswith("src/") and not re.search(r"(?:^|/)tests(?:/|\.rs$)", name):
            for attribute in re.finditer(r"#\[cfg\([^\]]*\btest\b[^\]]*\)\]", masked):
                declaration = re.search(r"[;{]", masked[attribute.end():])
                if declaration is None:
                    raise ValueError(f"unresolved test assertion scope: {name}")
                start = attribute.end() + declaration.start()
                end, depth = start + 1, int(masked[start] == "{")
                while depth and end < len(masked):
                    depth += (masked[end] == "{") - (masked[end] == "}")
                    end += 1
                ranges.append((attribute.start(), end))
        if ranges and any(not any(start <= test.start() < end for start, end in ranges)
                          for test in re.finditer(r"#\[test\]", masked)):
            ranges = []

        def assertion_scope(position):
            return not ranges or any(start <= position < end for start, end in ranges)

        for match in re.finditer(r"\b(?:pub(?:\([^)]*\))?\s+)?mod\s+(\w+)\s*;", masked):
            if not assertion_scope(match.start()):
                continue
            prefix = code[:match.start()]
            attribute = re.search(r'#\[path\s*=\s*"([^"]+)"\]\s*(?:#\[[^\]]*\]\s*)*$', prefix)
            inline = Path(*(module for start, end, module in inline_modules if start < match.start() < end))
            bases = {parent, parent / Path(name).stem, parent / inline, parent / Path(name).stem / inline}
            if attribute:
                candidates = {base / attribute[1] for base in bases} if inline != Path(".") else {parent / attribute[1]}
                candidates = {path for path in candidates if (root / path).resolve().is_relative_to(root.resolve())}
                if not candidates:
                    raise ValueError(f"escaping assertion helper: {name}:{attribute[1]}")
                existing = [path for path in candidates if (root / path).is_file()]
                if len(existing) != 1:
                    raise ValueError(f"unresolved/ambiguous assertion path: {name}:{attribute[1]}")
                references.extend(existing)
            else:
                module = match[1]
                candidates = {base / suffix for base in bases for suffix in (f"{module}.rs", f"{module}/mod.rs")}
                existing = [path for path in candidates if (root / path).is_file()]
                if len(existing) != 1:
                    raise ValueError(f"unresolved/ambiguous assertion module: {name}:{module}")
                references.extend(existing)
        for match in re.finditer(r"\b(include(?:_str|_bytes)?)!\s*\(", masked):
            if not assertion_scope(match.start()):
                continue
            literal = re.match(r'\s*"([^"\\]+)"\s*\)', code[match.end():])
            if literal is None:
                manifest_literal = re.match(
                    r'\s*concat!\(\s*env!\("CARGO_MANIFEST_DIR"\)\s*,\s*"/([^"\\]+)"\s*,?\s*\)\s*\)',
                    code[match.end():])
                if manifest_literal is not None:
                    if manifest_literal[1].endswith(".rs"):
                        references.append(Path(manifest_literal[1]))
                    continue
                if match[1] == "include":
                    raise ValueError(f"dynamic assertion include requires explicit review: {name}")
                continue
            if literal[1].endswith(".rs"):
                references.append(parent / literal[1])
        for reference in references:
            resolved = (root / reference).resolve()
            if not resolved.is_relative_to(root.resolve()):
                raise ValueError(f"escaping assertion helper: {name}:{reference}")
            relative = resolved.relative_to(root.resolve()).as_posix()
            path = root
            for part in reference.parts:
                path /= part
                if path.is_symlink():
                    raise ValueError(f"aliased assertion helper: {reference}")
            repository_path(root, relative)
            pending.append(relative)
    return sorted(seen)


def load_policy(root, manifest, rust_tests):
    """Require explicit hash-linked approval at every root; absence is never live mode."""
    root = Path(root).resolve()
    path = repository_path(root, POLICY)
    if not path.exists():
        raise ValueError("historical audit requires approved retirement policy")
    policy = json.loads(path.read_bytes(), object_pairs_hook=unique_object)
    fields = {"schema_version", "mode", "baseline", "historical_sources", "review", "contract_groups",
              "retired_paths", "supplemental_transitions", "release_qualifications", "mapping_delta", "consumer_inventory"}
    if (not isinstance(policy, dict) or set(policy) != fields or type(policy["schema_version"]) is not int
            or policy["schema_version"] != 1 or policy["mode"] != "historical_retirement"
            or type(policy["mapping_delta"]) is not int or policy["mapping_delta"] != 0):
        raise ValueError("invalid historical retirement policy; mapping delta must remain zero")
    # Policy binds the on-disk frozen ledger. Audit callers may deliberately pass
    # mutated copies to exercise the ordinary drift diagnostics below this gate.
    frozen_data = repository_path(root, "tests/retirement/coverage.json").read_bytes()
    frozen = json.loads(frozen_data, object_pairs_hook=unique_object)
    ids = original_ids(frozen)
    fingerprint = hashlib.sha256(("\n".join(ids) + "\n").encode()).hexdigest()
    baseline = policy["baseline"]
    if (not isinstance(baseline, dict) or set(baseline) != {"path", "sha256", "original_method_count", "original_ids_sha256"}
            or baseline["path"] != "tests/retirement/coverage.json"
            or baseline["sha256"] != BASELINE_SHA256
            or baseline["original_method_count"] != 941 or len(ids) != 941 or len(set(ids)) != 941
            or baseline["original_ids_sha256"] != fingerprint
            or fingerprint != "a48118da016436fea96b135e5e6a799eaab6d249f617a901da1a288b05f10b0a"):
        raise ValueError("historical baseline ID/count linkage mismatch")
    pinned_bytes(root, {key: baseline[key] for key in ("path", "sha256")})
    if not isinstance(policy["historical_sources"], dict) or policy["historical_sources"].get("path") != REGISTRY:
        raise ValueError("historical registry path mismatch")
    pinned_registry = json.loads(pinned_bytes(root, policy["historical_sources"]), object_pairs_hook=unique_object)
    from retirement_sources import load_registry
    registry = load_registry(root)
    if registry != pinned_registry:
        raise ValueError("historical registry changed during policy validation")
    if (registry.get("coverage") != {key: baseline[key] for key in ("path", "sha256")}
            or registry.get("original_method_count") != 941 or registry.get("original_ids_sha256") != fingerprint):
        raise ValueError("historical registry baseline linkage mismatch")
    review = json.loads(pinned_bytes(root, policy["review"]), object_pairs_hook=unique_object)
    if (not isinstance(review, dict) or type(review.get("schema_version")) is not int or review["schema_version"] != 1
            or review.get("approval_status") != "parent_approved"
            or review.get("scope") != "historical_audit_cutover" or review.get("user_policy_approved") is not True
            or review.get("baseline") != baseline
            or type(review.get("mapping_delta")) is not int or review["mapping_delta"] != 0
            or not isinstance(review.get("retained_native_contracts"), dict)
            or not {"cli", "data_formats", "safety"} <= set(review["retained_native_contracts"])
            or any(not isinstance(value, str) or not value.strip() for value in review["retained_native_contracts"].values())
            or not isinstance(review.get("material_blockers"), list)):
        raise ValueError("historical cutover missing typed parent approval or baseline linkage")
    if review.get("policy_payload_sha256") != policy_payload_sha256(policy):
        raise ValueError("approved policy semantic payload digest mismatch")
    if ("provenance_check" in review
            and review["provenance_check"].get("historical_sources") != policy["historical_sources"]):
        raise ValueError("approved review historical registry linkage mismatch")
    versions = {(entry["path"], entry["sha256"]) for entry in registry["sources"]}
    for entry in frozen["files"]:
        for field in ("sha256", "original_sha256"):
            if field in entry and (entry["path"], entry[field]) not in versions:
                raise ValueError(f"missing historical original source version: {entry['path']}")
    seen, group_names, blockers = set(), set(), list(review["material_blockers"])
    groups = policy["contract_groups"]
    if not isinstance(groups, list) or not groups:
        raise ValueError("missing contract groups")
    for group in groups:
        if (not isinstance(group, dict) or set(group) != {"id", "original_ids", "disposition", "native_contract",
                "assertion_scope", "evidence", "native_tests", "blockers"}
                or not isinstance(group["id"], str) or not group["id"] or group["id"] in group_names
                or group["disposition"] != "historical_implementation" or group["native_contract"] != "retained"
                or not isinstance(group["assertion_scope"], str) or not group["assertion_scope"].strip()
                or not isinstance(group["original_ids"], list) or not group["original_ids"]
                or any(not isinstance(identity, str) for identity in group["original_ids"])
                or len(set(group["original_ids"])) != len(group["original_ids"])
                or not isinstance(group["blockers"], list)):
            raise ValueError("invalid/pending contract group or unsupported user waiver")
        selected = set(group["original_ids"])
        if selected - set(ids) or selected & seen:
            raise ValueError("unknown or overlapping contract group IDs")
        seen.update(selected)
        group_names.add(group["id"])
        if not isinstance(group["evidence"], list) or not group["evidence"]:
            raise ValueError("missing contract group evidence")
        for reference in group["evidence"]:
            pinned_bytes(root, reference)
        if not isinstance(group["native_tests"], list) or not group["native_tests"]:
            raise ValueError("missing retained native test proof")
        for test in group["native_tests"]:
            parts = test.split("::")
            if len(parts) != 3 or parts[0] != "rust" or rust_tests(root, parts[1]).count(parts[2]) != 1:
                raise ValueError(f"absent retained native test: {test}")
        evidence_paths = {reference["path"] for reference in group["evidence"]}
        test_sources = {test.split("::")[1] for test in group["native_tests"]}
        missing = set(assertion_sources(root, test_sources)) - evidence_paths
        if missing:
            raise ValueError(f"unpinned native assertion test/helper sources: {sorted(missing)}")
        blockers.extend(group["blockers"])
    if seen != set(ids):
        raise ValueError("omitted original IDs in contract groups")
    if "cohort_counts" in review:
        counts = {group["id"]: {"files": len({identity.split("::")[1] for identity in group["original_ids"]}),
                                "identities": len(group["original_ids"])} for group in groups}
        if review["cohort_counts"] != counts:
            raise ValueError("approved review cohort scope mismatch")
    for reference in review.get("accepted_layer_evidence", []):
        record = json.loads(pinned_bytes(root, reference), object_pairs_hook=unique_object)
        if (record.get("approval_status") != "parent_approved"
                or type(record.get("mapping_delta")) is not int or record["mapping_delta"] != 0):
            raise ValueError("layer evidence is not approved zero-mapping-delta proof")
        # These are current evidence-file pins, unlike dated capture source maps.
        fixtures = list(record.get("fixtures", []))
        validation = record.get("final_validation", {})
        fixtures.extend({"path": name, "bytes": identity[0], "sha256": identity[1]}
                        for name, identity in validation.get("integration_fixture_identities", {}).items())
        for fixture in fixtures:
            data = pinned_bytes(root, {key: fixture[key] for key in ("path", "sha256")})
            if "bytes" in fixture and (type(fixture["bytes"]) is not int or len(data) != fixture["bytes"]):
                raise ValueError(f"layer fixture byte length mismatch: {fixture['path']}")
        for name, sha256 in validation.get("strong_integration", {}).get("fixture_source_sha256", {}).items():
            pinned_bytes(root, {"path": name, "sha256": sha256})
        retired_helpers = [entry["path"] for entry in record.get("retired_helpers", [])]
        retired_helpers.extend(validation.get("retired_helper_identities", {}))
        for name in retired_helpers:
            absent_path(root, name)
    for obligation in review.get("known_legacy_obligations", []):
        if obligation.get("native_gap_found") is True and (not review["material_blockers"]
                or not any(group["blockers"] for group in groups)):
            raise ValueError("native blocker gap missing material and affected group blockers")
    retired = policy["retired_paths"]
    if not isinstance(retired, list) or len(set(retired)) != len(retired):
        raise ValueError("duplicate/invalid retired paths")
    cutover = {entry["path"] for entry in registry["sources"] if "cutover" in entry["roles"]}
    required = ({entry["path"] for entry in frozen["files"]}
                | {name for name in cutover if name.startswith("runner/")}
                | {entry["path"] for entry in registry["sources"] if "tracked_bytecode" in entry["roles"]})
    if set(retired) != required:
        raise ValueError("retired paths must exactly cover original tests and cutover runner sources")
    for name in retired:
        repository_path(root, name)
    if policy["release_qualifications"] != {"macos": "open", "msrv": "open", "installation": "open"}:
        raise ValueError("release qualifications must remain open")
    transitions, supplemental = {}, {entry["path"]: entry for entry in frozen.get("supplemental_python", [])}
    if not isinstance(policy["supplemental_transitions"], list):
        raise ValueError("invalid supplemental transitions")
    for change in policy["supplemental_transitions"]:
        if (not isinstance(change, dict) or set(change) != {"path", "old_sha256", "new_sha256", "preserved_methods", "retired_scope"}
                or change["path"] != "tests/test_wrapper.py" or change["path"] in transitions
                or change["path"] not in supplemental or not isinstance(change["retired_scope"], str)
                or not change["retired_scope"].strip()):
            raise ValueError("invalid supplemental transition")
        entry = supplemental[change["path"]]
        expected = {f"{cls}.{method}" for cls, names in entry["classes"].items() for method in names}
        if (change["old_sha256"] != entry["sha256"] or change["new_sha256"] == change["old_sha256"]
                or not isinstance(change["new_sha256"], str) or not re.fullmatch(r"[0-9a-f]{64}", change["new_sha256"])
                or not isinstance(change["preserved_methods"], list)
                or len(change["preserved_methods"]) != len(expected) or set(change["preserved_methods"]) != expected):
            raise ValueError("supplemental transition hash/method linkage mismatch")
        transitions[change["path"]] = change
        if "supplemental_wrapper" in review:
            approved = review["supplemental_wrapper"]
            if any(approved.get(key) != change[key] for key in ("path", "old_sha256", "new_sha256")):
                raise ValueError("approved wrapper transition linkage mismatch")
    if "supplemental_wrapper" in review and set(transitions) != {"tests/test_wrapper.py"}:
        raise ValueError("missing approved wrapper transition")
    from retirement_consumers import validate_inventory
    inventory = json.loads(pinned_bytes(root, policy["consumer_inventory"]), object_pairs_hook=unique_object)
    consumer_errors = validate_inventory(root, inventory, retired)
    if consumer_errors:
        raise ValueError("consumer inventory: " + "; ".join(consumer_errors))
    return {"policy": policy, "registry": registry, "review": review, "blockers": blockers,
            "supplemental_transitions": transitions, "baseline_matches_frozen": manifest == frozen,
            "consumer_inventory": inventory}
