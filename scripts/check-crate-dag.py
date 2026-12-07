#!/usr/bin/env python3
"""Check workspace production dependency layers and the Barge gateway seam."""

import importlib.util
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]

LAYERS = [
    "core catalog changelog data env exec json-schema process runtime-plan state",
    "ui context deps kernel test-support tui cli secrets",
    "manifest routing scan bootstrap docs-policy",
    "tasks execution",
    "containers release rhai managed contracts",
    "runtime builtin doctor deploy",
]
LAYER = {"effigy-" + name: rank for rank, names in enumerate(LAYERS) for name in names.split()}
PEERS = {("effigy-kernel", "effigy-ui"), ("effigy-cli", "effigy-ui"),
         ("effigy-tui", "effigy-ui"), ("effigy-secrets", "effigy-kernel"),
         ("effigy-test-support", "effigy-kernel"), ("effigy-execution", "effigy-tasks")}
KEY = r'(?:[A-Za-z0-9_-]+|"[A-Za-z0-9_-]+"|\'[A-Za-z0-9_-]+\')'


def sections(path):
    """Read relevant TOML statements, retaining multiline values and table headers.

    This deliberately rejects unrecognized statements in the tables we inspect,
    rather than silently overlooking a dependency or workspace member.
    """
    section = ""
    statements = []
    pending = ""
    depth = 0
    quote = None
    escaped = False
    for number, line in enumerate(path.read_text().splitlines(), 1):
        clean = ""
        for char in line:
            if quote:
                clean += char
                if escaped:
                    escaped = False
                elif char == "\\" and quote == '"':
                    escaped = True
                elif char == quote:
                    quote = None
            elif char in "\"'":
                quote = char
                clean += char
            elif char == "#":
                break
            else:
                clean += char
        clean = clean.strip()
        if not clean:
            continue
        if not pending and clean.startswith("["):
            match = re.fullmatch(r'\[\s*(.*?)\s*\]', clean)
            if not match:
                raise ValueError(f"{path}:{number}: unsupported table header")
            section = match.group(1)
            continue
        if not pending:
            start = number
        pending += " " + clean
        # Brackets inside strings have no effect on statement completeness.
        scrubbed = re.sub(r'''"(?:\\.|[^"\\])*"|'[^']*' ''', '', clean + ' ')
        depth += sum(scrubbed.count(c) for c in '[{') - sum(scrubbed.count(c) for c in ']}')
        if depth == 0 and quote is None:
            statements.append((section, start, pending.strip()))
            pending = ""
        elif depth < 0:
            raise ValueError(f"{path}:{start}: unbalanced statement")
    if pending:
        raise ValueError(f"{path}: incomplete statement")
    return statements


def entries(path):
    result = []
    for section, line, statement in sections(path):
        match = re.match(rf'^({KEY})(?:\.({KEY}))?\s*=\s*(.+)$', statement, re.S)
        if not match:
            if section == "workspace" or section.endswith("dependencies") or section.startswith("dependencies."):
                raise ValueError(f"{path}:{line}: unsupported TOML statement: {statement}")
            continue
        key, subkey, value = match.groups()
        result.append((section, line, key.strip("\"'"), subkey and subkey.strip("\"'"), value))
    return result


def dependencies(path, parsed=None):
    """Return section, alias and package for dependency declarations."""
    if parsed is None:
        parsed = entries(path)
    records = {}
    for section, line, key, subkey, value in parsed:
        if section == "dependencies" or section.endswith(".dependencies") or section.endswith("dev-dependencies") or section.endswith("build-dependencies"):
            record = records.setdefault((section, key), [line, key, False])
            package = re.search(r'''(?:^|[,{]\s*)package\s*=\s*["']([^"']+)["']''', value)
            if subkey == "package":
                package = re.match(r'''["']([^"']+)["']''', value)
            if package:
                record[1] = package.group(1)
            if subkey == "workspace" and value.strip() == "true" or re.search(r'\bworkspace\s*=\s*true\b', value):
                record[2] = True
        elif re.search(r"(?:^|\.)(?:dependencies|dev-dependencies|build-dependencies)\.", section):
            table, alias = section.rsplit(".", 1)
            alias = alias.strip("\"'")
            record = records.setdefault((table, alias), [line, alias, False])
            if key == "package":
                match = re.match(r'''["']([^"']+)["']''', value)
                if match:
                    record[1] = match.group(1)
            if key == "workspace" and value.strip() == "true":
                record[2] = True
    return [(section, alias, *record) for (section, alias), record in records.items()]


def scan(root):
    findings = []
    manifest = root / "Cargo.toml"
    parsed = {manifest: entries(manifest)}
    root_entries = parsed[manifest]
    member_values = [value for section, _, key, subkey, value in root_entries if section == "workspace" and key == "members" and not subkey]
    if len(member_values) != 1 or not re.fullmatch(r'''\[\s*(?:(?:["'][^"']+["'])\s*,?\s*)*\]''', member_values[0]):
        raise ValueError(f"{manifest}: workspace.members must be a literal string array")
    patterns = re.findall(r'''["']([^"']+)["']''', member_values[0])
    members = set()
    for pattern in patterns:
        if pattern.startswith("crates/"):
            matches = list(root.glob(pattern))
            if not matches:
                raise ValueError(f"{manifest}: workspace member {pattern} does not exist")
            members.update(p for p in matches if p.is_dir())
    workspace = {alias: package for section, alias, _, package, _ in dependencies(manifest, root_entries) if section == "workspace.dependencies"}
    graph = {}
    for member in sorted(members):
        manifest_path = member / "Cargo.toml"
        parsed[manifest_path] = entries(manifest_path)
        names = [value.strip().strip("\"'") for section, _, key, subkey, value in parsed[manifest_path] if section == "package" and key == "name" and not subkey]
        if len(names) != 1:
            raise ValueError(f"{manifest_path}: expected one package name")
        name = names[0]
        if name == "effigy-gateway":
            findings.append(f"{manifest_path}: retired effigy-gateway must not be a workspace member")
        elif name not in LAYER:
            findings.append(f"{manifest_path}: unclassified workspace crate {name}; update scripts/check-crate-dag.py and docs/knowledge/architecture/010-package-map.md")
        graph[name] = []
    for path in [manifest] + sorted((root / "crates").glob("*/Cargo.toml")):
        member = path.parent in members
        if path not in parsed:
            parsed[path] = entries(path)
        name = next((value.strip().strip("\"'") for section, _, key, subkey, value in parsed[path] if section == "package" and key == "name" and not subkey), "")
        for section, alias, line, package, inherited in dependencies(path, parsed[path]):
            package = workspace.get(alias, package) if inherited else package
            location = f"{path.relative_to(root)}:{line}"
            if package == "effigy-gateway" or alias == "effigy-gateway":
                findings.append(f"{location}: retired effigy-gateway dependency is forbidden")
            if path != manifest and section == "dependencies":
                if package == "barge-gateway":
                    findings.append(f"{location}: barge-gateway belongs only in the root crate")
                if package == "barge-containers" and name != "effigy-containers":
                    findings.append(f"{location}: barge-containers belongs only in effigy-containers")
                if member and package.startswith("effigy-"):
                    graph[name].append(package)
                    if name in LAYER and package not in LAYER:
                        findings.append(f"{location}: unclassified internal dependency {package}")
                    elif name in LAYER and package in LAYER:
                        source, target = LAYER[name], LAYER[package]
                        allowed = target < source or (source == target and ((source == 2 and package == "effigy-manifest" and name != package) or (name, package) in PEERS))
                        if not allowed:
                            findings.append(f"{location}: forbidden layer dependency {name} -> {package}")
    visited, active = set(), set()
    def visit(name):
        if name in active:
            findings.append(f"dependency cycle involving {name}")
            return
        if name in visited:
            return
        active.add(name)
        for dependency in graph.get(name, []):
            visit(dependency)
        active.remove(name)
        visited.add(name)
    for name in graph:
        visit(name)
    boundary = None
    for path in sorted((root / "src").rglob("*.rs")):
        rel = path.relative_to(root)
        if ("tests" in rel.parts or rel.stem == "tests" or rel.stem.startswith("test_") or rel.stem.endswith(("_test", "_tests"))) or rel.as_posix() == "src/bin/effigy.rs" or rel.parts[:3] in (("src", "runner", "gateway_client"), ("src", "runner", "gateway_command")):
            continue
        original = path.read_text(errors="replace")
        if "barge_gateway" not in original:
            continue
        if boundary is None:
            spec = importlib.util.spec_from_file_location("barge_boundary", ROOT / "scripts/check-barge-container-boundary.py")
            boundary = importlib.util.module_from_spec(spec)
            spec.loader.exec_module(boundary)
        source = boundary._mask_literals(boundary._production_view(original))
        for match in re.finditer(r'\bbarge_gateway\b', source):
            findings.append(f"{rel}:{source.count(chr(10), 0, match.start()) + 1}: barge_gateway must stay in the gateway adapters")
    return findings


def self_test():
    import tempfile

    current = scan(ROOT)
    if current:
        return current
    with tempfile.TemporaryDirectory(prefix="effigy-crate-dag-") as tmp:
        root = Path(tmp)
        (root / "crates").mkdir()
        (root / "src/runner").mkdir(parents=True)
        def fixture(crate, dependency, expected):
            (root / "Cargo.toml").write_text(f'[workspace]\nmembers = ["crates/{crate}"]\n')
            path = root / "crates" / crate
            path.mkdir(exist_ok=True)
            (path / "Cargo.toml").write_text(f'[package]\nname = "{crate}"\n[dependencies]\n{dependency}\n')
            result = scan(root)
            if not any(expected in finding for finding in result):
                raise AssertionError(f"fixture {crate}: expected {expected}, got {result}")
        fixture("effigy-new", "", "unclassified workspace crate")
        fixture("effigy-core", 'renamed = { package = "effigy-manifest", version = "1" }', "forbidden layer dependency")
        fixture("effigy-containers", 'effigy-release = "1"', "forbidden layer dependency")
        fixture("effigy-runtime", 'effigy-doctor = "1"', "forbidden layer dependency")
        fixture("effigy-gateway", "", "retired effigy-gateway")
        fixture("effigy-core", 'alias = { package = "barge-gateway", version = "1" }', "barge-gateway belongs")
        fixture("effigy-core", 'barge-containers = "1"', "barge-containers belongs")
        fixture("effigy-core", 'alias = { package = "effigy-gateway", version = "1" }', "retired effigy-gateway")
        fixture("effigy-core", '[dev-dependencies.old]\npackage = "effigy-gateway"\nversion = "1"', "retired effigy-gateway")
        (root / "Cargo.toml").write_text('[workspace]\nmembers = ["crates/effigy-core"]\n')
        (root / "crates/effigy-core/Cargo.toml").write_text('[package]\nname = "effigy-core"\n[dependencies]\n')
        source = root / "src/runner/rogue.rs"
        source.write_text('#[cfg(test)]\nmod tests { use barge_gateway::Client; }\n// barge_gateway::comment\n')
        assert not scan(root), "test-only imports and comments must be allowed"
        source.write_text(source.read_text() + 'use barge_gateway::Client;\n')
        assert any("barge_gateway must stay" in finding for finding in scan(root)), "production import must fail"
    print("[ok] crate DAG and gateway boundary self-test")
    return []


def main():
    try:
        if sys.argv[1:] == ["--self-test"]:
            findings = self_test()
        elif not sys.argv[1:]:
            findings = scan(ROOT)
        else:
            raise ValueError("usage: check-crate-dag.py [--self-test]")
    except (OSError, ValueError, AssertionError) as error:
        print(f"[fail] {error}", file=sys.stderr)
        return 1
    for finding in findings:
        print(f"[fail] {finding}", file=sys.stderr)
    if not findings and not sys.argv[1:]:
        print("[ok] crate DAG and gateway boundary")
    return bool(findings)


if __name__ == "__main__":
    sys.exit(main())
