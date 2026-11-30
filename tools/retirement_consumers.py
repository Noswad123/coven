"""Read-only lexical/AST consumer inventory, not universal execution-denial proof.

build_inventory emits an UNREVIEWED draft. A parent must assign roles, reasons and
exact observations as allowances before hashing it into an approved policy.
"""

import ast
from collections import Counter
import fnmatch
import hashlib
import os
from pathlib import Path
import re
import shlex
import sys

from retirement_policy import repository_path


SCOPE = "retirement_consumers_v1"
ROLES = {"native_gate", "independent_python", "historical_tooling", "audit_fixture", "development_tool", "gate_recipe"}
EXCLUDED = {"__pycache__", "target", ".git", ".cache", ".pytest_cache", ".venv", "venv"}


def scoped_paths(root, retired_paths):
    root = Path(root).resolve()
    retired = set(retired_paths)
    result = set()
    for base in ("tools", "tests", "src", "scripts", ".github/workflows"):
        start = root / base
        if start.is_symlink():
            raise ValueError(f"aliased consumer scope: {base}")
        for directory, dirs, files in os.walk(start, followlinks=False):
            dirs[:] = sorted(name for name in dirs if name not in EXCLUDED)
            for name in dirs:
                if (Path(directory) / name).is_symlink():
                    raise ValueError(f"aliased consumer scope: {Path(directory) / name}")
            for filename in files:
                path = Path(directory) / filename
                name = path.relative_to(root).as_posix()
                included = (path.suffix == ".py" or base == "scripts" and path.suffix == ".sh"
                            or base == ".github/workflows" and path.suffix in {".yml", ".yaml"})
                if included and name not in retired:
                    repository_path(root, name)
                    if not path.is_file():
                        raise ValueError(f"nonregular consumer: {name}")
                    result.add(name)
    for name in ("justfile", "bin/coven"):
        path = repository_path(root, name)
        if path.exists():
            if not path.is_file():
                raise ValueError(f"nonregular consumer: {name}")
            result.add(name)
    return sorted(result)


def retired_aliases(retired_paths):
    result = {"runner"}
    for name in retired_paths:
        path = Path(name)
        if path.suffix == ".py":
            result.add(name[:-3].replace("/", "."))
            result.add(path.stem)
    return result


def observations(root, name, retired_paths):
    """Return exact {kind,line,target} observations for explicit parent review."""
    text = repository_path(Path(root), name).read_text(encoding="utf-8")
    aliases = retired_aliases(retired_paths)
    found = set()

    def retired(module):
        return any(module == alias or module.startswith(alias + ".") for alias in aliases)

    if name.endswith(".py"):
        tree = ast.parse(text, filename=name)
        current_paths = scoped_paths(Path(root), retired_paths)
        stems = Counter(Path(path).stem for path in current_paths if path.endswith(".py"))
        local_modules = {path[:-3].replace("/", "."): path for path in current_paths if path.endswith(".py")}
        local_modules.update({Path(path).stem: path for path in current_paths if path.endswith(".py") and stems[Path(path).stem] == 1})
        loaders = {"__import__", "exec", "eval"}
        modules = {}
        for node in ast.walk(tree):
            if isinstance(node, ast.Import):
                modules.update({item.asname or item.name.split(".")[0]: item.name for item in node.names})
            elif isinstance(node, ast.ImportFrom):
                for item in node.names:
                    modules[item.asname or item.name] = f"{node.module}.{item.name}"

        def function_name(node):
            if isinstance(node, ast.Name):
                return modules.get(node.id, node.id)
            if isinstance(node, ast.Attribute):
                return function_name(node.value) + "." + node.attr
            return "<dynamic>"

        for node in ast.walk(tree):
            if isinstance(node, ast.Assign):
                for target in node.targets:
                    if isinstance(target, ast.Name) and isinstance(node.value, (ast.Attribute, ast.Name)):
                        modules[target.id] = function_name(node.value)
        current_specs = {}
        for node in ast.walk(tree):
            if isinstance(node, ast.Call) and function_name(node.func).endswith("spec_from_file_location") and len(node.args) > 1:
                for literal in ast.walk(node.args[1]):
                    if isinstance(literal, ast.Constant) and isinstance(literal.value, str):
                        candidate = literal.value
                        if (candidate.endswith(".py") and candidate not in retired_paths
                                and candidate in current_paths):
                            current_specs[node.lineno] = candidate
        current_spec_names = {target.id: current_specs[node.value.lineno] for node in ast.walk(tree) if isinstance(node, ast.Assign)
                              and isinstance(node.value, ast.Call) and node.value.lineno in current_specs
                              for target in node.targets if isinstance(target, ast.Name)}

        def walk(node, nested=False):
            if isinstance(node, (ast.Import, ast.ImportFrom)):
                if isinstance(node, ast.Import):
                    imports = [item.name for item in node.names]
                else:
                    module = node.module or ""
                    if node.level:
                        package = Path(name).parent.parts
                        prefix = package[:len(package) - node.level + 1]
                        module = ".".join((*prefix, module)) if module else ".".join(prefix)
                    imports = [module, *(f"{module}.{item.name}" for item in node.names)]
                for module in imports:
                    if retired(module):
                        found.add(("nested_retired_import" if nested else "retired_import", node.lineno, module))
                    elif module in local_modules:
                        found.add(("local_import", node.lineno, local_modules[module]))
            if isinstance(node, ast.Call):
                function = function_name(node.func)
                if (function in loaders or function.rsplit(".", 1)[-1] in {
                        "__import__", "exec", "eval", "import_module", "spec_from_file_location", "exec_module", "SourceFileLoader", "run_path", "run_module"}):
                    target = node.args[0].value if node.args and isinstance(node.args[0], ast.Constant) and isinstance(node.args[0].value, str) else function
                    imports_retired = function.endswith(("import_module", "__import__")) and retired(target)
                    if function.endswith(("spec_from_file_location", "SourceFileLoader", "run_path", "run_module")):
                        imports_retired |= any(isinstance(value, ast.Constant) and isinstance(value.value, str)
                            and (value.value in retired_paths or value.value == "runner" or retired(value.value.removesuffix(".py")))
                            for argument in node.args for value in ast.walk(argument))
                    kind = ("nested_retired_import" if nested else "retired_import") if imports_retired else "dynamic_load" if nested else "top_level_dynamic_load"
                    if node.lineno in current_specs:
                        kind = "current_tool_load"
                        target = current_specs[node.lineno]
                    for spec, path in current_spec_names.items():
                        if function == spec + ".loader.exec_module":
                            kind, target = "current_tool_load", path
                    found.add((kind, node.lineno, target))
            if isinstance(node, ast.Constant) and isinstance(node.value, str):
                value = node.value
                if (re.search(r"\brunner(?:[/.]|\b)", value)
                        or any(alias.startswith("test_") and re.search(r"\b" + re.escape(alias) + r"\b", value) for alias in aliases)
                        or any(path in value for path in retired_paths)):
                    found.add(("historical_reference", node.lineno, "sha256:" + hashlib.sha256(value.encode()).hexdigest()))
            if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef, ast.Lambda)):
                body = node.body if isinstance(node.body, list) else [node.body]
                for child in body:
                    walk(child, True)
                for child in ast.iter_child_nodes(node):
                    if child not in body:
                        walk(child, nested)
            else:
                for child in ast.iter_child_nodes(node):
                    walk(child, nested)
        walk(tree)
    else:
        for line_number, line in enumerate(text.splitlines(), 1):
            try:
                line = " ".join(shlex.split(line, comments=True))
            except ValueError:
                line = "" if line.lstrip().startswith("#") else line
            if (re.search(r"\brunner(?:[/.]|\b)", line)
                    or any(path in line for path in retired_paths)
                    or any(alias.startswith("test_") and re.search(r"\b" + re.escape(alias) + r"\b", line) for alias in aliases)
                    or any(re.search(r"\b(?:from|import)\s+" + re.escape(alias) + r"\b", line) for alias in aliases)):
                found.add(("retired_gate_reference", line_number, line.strip()))
            if re.search(r"\bpython(?:\d+(?:\.\d+)*)?\s+['\"]?\$", line):
                found.add(("dynamic_gate_target", line_number, line.strip()))
    return [{"kind": kind, "line": line, "target": target} for kind, line, target in sorted(found)]


def build_inventory(root, retired_paths):
    root = Path(root).resolve()
    entries = [{"path": name, "sha256": hashlib.sha256((root / name).read_bytes()).hexdigest(),
                "role": "unreviewed", "reason": "", "allowances": []}
               for name in scoped_paths(root, retired_paths)]
    extras = []
    runner = root / "runner"
    if runner.is_symlink():
        raise ValueError("aliased runner tree")
    for directory, dirs, files in os.walk(runner, followlinks=False):
        for item in dirs + files:
            path = Path(directory) / item
            if path.is_symlink():
                raise ValueError(f"aliased runner tree entry: {path}")
        for filename in files:
            path = Path(directory) / filename
            name = path.relative_to(root).as_posix()
            if name not in retired_paths:
                if not path.is_file():
                    raise ValueError(f"nonregular runner entry: {name}")
                extras.append({"path": name, "sha256": hashlib.sha256(path.read_bytes()).hexdigest(), "reason": ""})
    return {"schema_version": 1, "scope": SCOPE, "entries": entries,
            "prepare_only_runner_files": sorted(extras, key=lambda entry: entry["path"])}


def validate_inventory(root, inventory, retired_paths):
    """Validate exact current scope/hashes and reviewed exceptions; return errors."""
    root = Path(root).resolve()
    errors = []
    if (not isinstance(inventory, dict) or set(inventory) != {"schema_version", "scope", "entries", "prepare_only_runner_files"}
            or type(inventory["schema_version"]) is not int or inventory["schema_version"] != 1
            or inventory["scope"] != SCOPE or not isinstance(inventory["entries"], list)
            or not isinstance(inventory["prepare_only_runner_files"], list)):
        return ["invalid consumer inventory schema"]
    entries = {}
    local_edges = []
    try:
        actual_paths = set(scoped_paths(root, retired_paths))
        for entry in inventory["entries"]:
            if (not isinstance(entry, dict) or set(entry) != {"path", "sha256", "role", "reason", "allowances"}
                    or not isinstance(entry["path"], str) or entry["path"] in entries
                    or entry["role"] not in ROLES or not isinstance(entry["reason"], str) or not entry["reason"].strip()
                    or not isinstance(entry["allowances"], list)):
                errors.append("invalid/duplicate/unreviewed consumer entry")
                continue
            name = entry["path"]
            entries[name] = entry
            if name not in actual_paths:
                errors.append(f"consumer outside current scope: {name}")
                continue
            path = repository_path(root, name)
            if hashlib.sha256(path.read_bytes()).hexdigest() != entry["sha256"]:
                errors.append(f"consumer source hash drift: {name}")
                continue
            historical = entry["role"] == "historical_tooling"
            if historical and not (re.fullmatch(r"tools/freeze_[a-z0-9_]+\.py", name)
                                   or re.fullmatch(r"(?:tools|tests)/.+_checks\.py", name)):
                errors.append(f"not a recognized historical tool: {name}")
            if entry["role"] == "audit_fixture" and not name.startswith("tools/tests/"):
                errors.append(f"not an audit fixture: {name}")
            if (name == "justfile" or name.startswith(".github/workflows/")) and entry["role"] != "gate_recipe":
                errors.append(f"default gate must be classified gate_recipe: {name}")
            allowed = {}
            for allowance in entry["allowances"]:
                if (not isinstance(allowance, dict) or set(allowance) != {"kind", "line", "target", "reason"}
                        or not isinstance(allowance["reason"], str) or not allowance["reason"].strip()
                        or type(allowance["line"]) is not int or not isinstance(allowance["target"], str)):
                    errors.append(f"invalid consumer allowance: {name}")
                    continue
                key = (allowance["kind"], allowance["line"], allowance["target"])
                if key in allowed:
                    errors.append(f"duplicate consumer allowance: {name}")
                allowed[key] = allowance
            for finding in observations(root, name, retired_paths):
                key = (finding["kind"], finding["line"], finding["target"])
                prohibited = finding["kind"] in {"retired_import", "retired_gate_reference", "dynamic_gate_target"}
                prohibited |= finding["kind"] == "nested_retired_import" and not historical
                prohibited |= finding["kind"] == "top_level_dynamic_load" and historical
                if finding["kind"] in {"local_import", "current_tool_load"}:
                    local_edges.append((name, finding["target"], finding["kind"], key in allowed))
                if prohibited or finding["kind"] != "local_import" and key not in allowed:
                    errors.append(f"unapproved consumer {finding['kind']}: {name}:{finding['line']}:{finding['target']}")
                allowed.pop(key, None)
            if allowed:
                errors.append(f"stale/unmatched consumer allowances: {name}")
        if set(entries) != actual_paths:
            errors.append(f"consumer file-set drift: missing={sorted(actual_paths - set(entries))}; stale={sorted(set(entries) - actual_paths)}")
        for source, target, kind, explicitly_allowed in local_edges:
            declaration = entries.get(target)
            if declaration is None or declaration["role"] == "historical_tooling" and (
                    entries[source]["role"] not in {"historical_tooling", "audit_fixture"}
                    or not explicitly_allowed):
                errors.append(f"active Python binds undeclared/historical tool: {source}:{target}")
        # Gate recipes may reference declared current tools, never opt-in captures.
        recipes = set()
        if "justfile" in entries:
            headers = re.findall(r"^([a-zA-Z_][\w-]*)(?:[^:\n]*):([^\n]*)", (root / "justfile").read_text(), re.M)
            recipes = {name for name, dependencies in headers}
            for name, dependencies in headers:
                for dependency in dependencies.split():
                    if dependency not in recipes:
                        errors.append(f"gate references unknown/dynamic recipe dependency: {name}:{dependency}")
        for name, entry in entries.items():
            if name.endswith(".py") or name not in actual_paths:
                continue
            for line in (root / name).read_text().splitlines():
                try:
                    words = shlex.split(line, comments=True)
                except ValueError:
                    words = []  # YAML/shell continuation fragments remain hash-bound.
                line = " ".join(words) if words else "" if line.lstrip().startswith("#") else line
                for index, word in enumerate(words):
                    if not re.fullmatch(r"(?:.*/)?python(?:\d+(?:\.\d+)*)?", word):
                        continue
                    arguments = words[index + 1:]
                    while arguments and arguments[0].startswith("-") and arguments[0] not in {"-m", "-c", "--"}:
                        option = arguments.pop(0)
                        if option in {"-W", "-X"} and arguments:
                            arguments.pop(0)
                    if not arguments:
                        errors.append(f"gate Python target is not explicit: {name}")
                        continue
                    target = arguments[0]
                    if target == "--":
                        arguments = arguments[1:]
                        target = arguments[0] if arguments else ""
                    if target == "-c":
                        code = arguments[1] if len(arguments) > 1 else ""
                        if not code or "$" in code or re.search(r"\b(?:__import__|import_module|exec|eval|run_path|run_module|spec_from_file_location)\s*\(", code):
                            errors.append(f"dynamic gate Python code: {name}")
                        continue
                    if target == "-m":
                        module = arguments[1] if len(arguments) > 1 else ""
                        if module.split(".")[0] in sys.stdlib_module_names:
                            continue
                        target = module.replace(".", "/") + ".py"
                    declaration = entries.get(target)
                    if declaration is None or declaration["role"] == "historical_tooling":
                        errors.append(f"gate Python target is undeclared/dynamic/historical: {name}:{target}")
                for reference in re.findall(r"\b(?:tools|scripts|tests)/[\w./-]+\.(?:py|sh)\b", line):
                    target = entries.get(reference)
                    if target is None or target["role"] == "historical_tooling":
                        errors.append(f"gate references undeclared/historical tool: {name}:{reference}")
                for module in re.findall(r"\b(?:tools|scripts|tests)\.[a-zA-Z_][\w.]*", line):
                    reference = module.replace(".", "/") + ".py"
                    target = entries.get(reference)
                    if target is None or target["role"] == "historical_tooling":
                        errors.append(f"gate references undeclared/historical module: {name}:{module}")
                for recipe in re.findall(r"\bjust\s+([a-zA-Z_][\w-]*)", line):
                    if recipe not in recipes:
                        errors.append(f"gate references unknown just recipe: {name}:{recipe}")
                if re.search(r"\bunittest\s+discover\b", line):
                    start = re.search(r"(?:-s|--start-directory)\s+([\w/.-]+)", line)
                    pattern = re.search(r"(?:-p|--pattern)\s+['\"]?([\w.*?-]+)", line)
                    prefix = start[1].rstrip("/") + "/" if start else ""
                    for target_name, target in entries.items():
                        if (target_name.startswith(prefix) and fnmatch.fnmatch(Path(target_name).name, pattern[1] if pattern else "test*.py")
                                and target["role"] == "historical_tooling"):
                            errors.append(f"gate discovery executes historical tool: {name}:{target_name}")
        extra_names = set()
        for entry in inventory["prepare_only_runner_files"]:
            if (not isinstance(entry, dict) or set(entry) != {"path", "sha256", "reason"}
                    or not isinstance(entry["path"], str) or not re.fullmatch(r"runner/(?:[\w-]+/)*__pycache__/[\w.-]+\.pyc", entry["path"])
                    or entry["path"] in extra_names or entry["path"] in retired_paths
                    or not isinstance(entry["sha256"], str) or not re.fullmatch(r"[0-9a-f]{64}", entry["sha256"])
                    or not isinstance(entry["reason"], str) or not entry["reason"].strip()):
                errors.append("invalid/unreviewed prepare-only runner bytecode entry")
                continue
            extra_names.add(entry["path"])
            path = repository_path(root, entry["path"])
            if path.exists():
                if not path.is_file() or hashlib.sha256(path.read_bytes()).hexdigest() != entry["sha256"]:
                    errors.append(f"prepare-only runner bytecode drift: {entry['path']}")
    except (OSError, ValueError, TypeError, KeyError, SyntaxError) as error:
        errors.append(f"consumer inventory: {error}")
    return sorted(set(errors))


def validate_runner_tree(root, inventory, retired_paths, *, prepare=False):
    root = Path(root).resolve()
    runner = root / "runner"
    if not prepare:
        return ["retired runner tree still exists"] if runner.exists() or runner.is_symlink() else []
    allowed = {name for name in retired_paths if name.startswith("runner/")}
    allowed.update(entry["path"] for entry in inventory["prepare_only_runner_files"])
    directories = {parent.as_posix() for name in allowed for parent in Path(name).parents if parent != Path(".")}
    errors = []
    if runner.is_symlink() or runner.exists() and not runner.is_dir():
        return ["aliased/non-directory runner tree"]
    for directory, dirs, files in os.walk(runner, followlinks=False):
        for item in dirs + files:
            path = Path(directory) / item
            name = path.relative_to(root).as_posix()
            if path.is_symlink() or (name not in directories if path.is_dir() else name not in allowed or not path.is_file()):
                errors.append(f"unknown/aliased runner tree entry: {name}")
    return sorted(errors)
