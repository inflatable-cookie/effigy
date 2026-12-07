#!/usr/bin/env python3
"""Ratchet production dependencies between top-level runner modules."""

import importlib.util
import json
import re
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location("barge_boundary", ROOT / "scripts/check-barge-container-boundary.py")
boundary = importlib.util.module_from_spec(spec)
spec.loader.exec_module(boundary)
IDENT = r"[A-Za-z_][A-Za-z_0-9]*"
TOKEN = re.compile(rf"{IDENT}|::|[{{}},*;]")


def production(path):
    return boundary._mask_literals(boundary._production_view(path.read_text()))


def files(root):
    for path in sorted((root / "src/runner").rglob("*.rs")):
        stem = path.stem
        if "tests" in path.relative_to(root / "src/runner").parts or stem in ("tests", "test_support") or stem.startswith("test_") or stem.endswith(("_test", "_tests")):
            continue
        yield path


def owner(path, runner):
    rel = path.relative_to(runner)
    return rel.parts[0] if len(rel.parts) > 1 else rel.stem


def first_targets(text):
    """Read the first path component(s), including a use-tree group."""
    tokens = (match.group() for match in TOKEN.finditer(text))
    first = next(tokens, "")
    if first != "{":
        return {first} if re.fullmatch(IDENT, first) else set()
    result, depth, expect = set(), 1, True
    for token in tokens:
        if token == "{":
            depth += 1
            if depth == 1:
                expect = True
        elif token == "}":
            depth -= 1
            if depth == 0:
                break
        elif depth == 1 and token == ",":
            expect = True
        elif depth == 1 and expect:
            if re.fullmatch(IDENT, token):
                result.add(token)
            expect = False
    return result


def relative_targets(text, climbed, depth):
    """Resolve a super use tree until it reaches the runner module."""
    if climbed == depth:
        return first_targets(text)
    if climbed > depth:
        return set()
    text = text.lstrip()
    chain = re.match(r"(?:super\s*::\s*)+", text)
    if chain:
        return relative_targets(text[chain.end():], climbed + len(re.findall(r"\bsuper\b", chain.group())), depth)
    if not text.startswith("{"):
        return set()
    end = boundary._matching_brace_end(text, 0)
    result, start, nesting = set(), 1, 0
    for index in range(1, end):
        char = text[index]
        if char == "{":
            nesting += 1
        elif char == "}" and nesting:
            nesting -= 1
        elif (char == "," and not nesting) or (char == "}" and not nesting):
            result.update(relative_targets(text[start:index], climbed, depth))
            start = index + 1
    return result


def reexports(source, modules):
    """Map direct module re-exports to their owner, including grouped names."""
    result = {}
    pattern = rf"\b(?:pub(?:\s*\([^)]*\))?\s+)?use\s+({IDENT})\s*::\s*([^;]+);"
    for match in re.finditer(pattern, source):
        module, tail = match.groups()
        if module not in modules:
            continue
        for part in (tail.strip()[1:-1].split(",") if tail.strip().startswith("{") and tail.strip().endswith("}") else [tail]):
            item = re.fullmatch(rf"\s*({IDENT})(?:\s+as\s+({IDENT}))?\s*", part)
            if item:
                result[item.group(2) or item.group(1)] = module
    return result


def edges(root):
    runner = root / "src/runner"
    mod_path = runner / "mod.rs"
    original = boundary._mask_literals(boundary._mask_comments(mod_path.read_text()))
    visible = production(mod_path)
    declarations = rf"\bmod\s+({IDENT})\s*;"
    test_only = set(re.findall(declarations, original)) - set(re.findall(declarations, visible))
    paths = [p for p in files(root) if owner(p, runner) not in test_only]
    modules = {owner(p, runner) for p in paths} - {"mod"}
    aliases = reexports(visible, modules)
    found = set()
    for path in paths:
        source_owner = owner(path, runner)
        if source_owner == "mod":
            continue
        source = production(path)
        # Visibility scopes name an ancestor, not a dependency.
        source = re.sub(r"\bpub\s*\(\s*in\s+[^)]*\)", " ", source)
        rel = path.relative_to(runner)
        file_depth = len(rel.parts) - (rel.name == "mod.rs")
        # Braces in functions and use groups do not add a module level. Keep
        # their place on the stack so nested inline modules leave it correctly.
        events = re.compile(rf"\bmod\s+{IDENT}\s*\{{|[{{}}]|\bcrate\s*::\s*runner\s*::|\bsuper\s*::(?:\s*super\s*::)*")
        scopes = []
        inline_depth = 0
        relative_group_end = 0
        for match in events.finditer(source):
            token = match.group()
            if token.startswith("mod"):
                scopes.append(True)
                inline_depth += 1
                continue
            if token == "{":
                scopes.append(False)
                continue
            if token == "}":
                if scopes and scopes.pop():
                    inline_depth -= 1
                continue
            if token.startswith("super"):
                if match.start() < relative_group_end or source[:match.start()].rstrip().endswith("::"):
                    continue
                tail = source[match.end():]
                if tail.lstrip().startswith("{"):
                    opening = match.end() + len(tail) - len(tail.lstrip())
                    relative_group_end = boundary._matching_brace_end(source, opening)
                names = relative_targets(tail, len(re.findall(r"\bsuper\b", token)), file_depth + inline_depth)
            else:
                names = first_targets(source[match.end():])
            for name in names:
                target = name if name in modules else aliases.get(name)
                if target and target != source_owner:
                    found.add((source_owner, target))
    return modules, found


def unique_object(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError(f"duplicate config key: {key}")
        result[key] = value
    return result


def check(root):
    modules, actual = edges(root)
    config = json.loads((root / "config/runner-boundaries.json").read_text(), object_pairs_hook=unique_object)
    if not isinstance(config, dict) or set(config) != {"shared_plumbing", "command_facades", "core_modules", "allowed_edges"}:
        raise ValueError("config must contain shared_plumbing, command_facades, core_modules and allowed_edges")
    def names(value, label):
        if not isinstance(value, list) or any(not isinstance(x, str) for x in value) or value != sorted(set(value)):
            raise ValueError(f"{label} must be a sorted, unique string list")
        unknown = set(value) - modules
        if unknown:
            raise ValueError(f"{label}: unknown modules: {', '.join(sorted(unknown))}")
        return set(value)
    groups = [names(config[key], key) for key in ("shared_plumbing", "command_facades", "core_modules")]
    if sum(map(len, groups)) != len(set.union(*groups)):
        raise ValueError("module classifications overlap")
    missing = modules - set.union(*groups)
    if missing:
        raise ValueError(f"unclassified modules: {', '.join(sorted(missing))}")
    allowed = config["allowed_edges"]
    if not isinstance(allowed, dict) or list(allowed) != sorted(allowed):
        raise ValueError("allowed_edges must be a sorted map")
    expected = set()
    for source, targets in allowed.items():
        if source not in modules:
            raise ValueError(f"allowed_edges: unknown source {source}")
        targets = names(targets, f"allowed_edges.{source}")
        if not targets or source in targets or targets & groups[0]:
            raise ValueError(f"allowed_edges.{source}: empty, self or plumbing edge")
        expected.update((source, target) for target in targets)
    actual = {(source, target) for source, target in actual if target not in groups[0]}
    return [f"new edge: {a} -> {b}" for a, b in sorted(actual - expected)] + [f"stale edge: {a} -> {b}" for a, b in sorted(expected - actual)]


def self_test():
    with tempfile.TemporaryDirectory(prefix="runner-boundaries-") as tmp:
        root = Path(tmp)
        runner = root / "src/runner"
        runner.mkdir(parents=True)
        (root / "config").mkdir()
        (runner / "mod.rs").write_text("mod alpha; mod beta; mod gamma; pub use beta::exported;\n#[cfg(test)] mod helper;\n")
        (runner / "helper.rs").write_text("use crate::runner::gamma;")
        (runner / "beta.rs").write_text("")
        (runner / "gamma.rs").write_text("")
        alpha = runner / "alpha.rs"
        alpha.write_text('''use crate::runner::{beta::{thing, other}, gamma};
use super::{beta, exported};
pub(in crate::runner::gamma) fn visible() {}
use super::super::gamma;
// crate::runner::gamma
const S: &str = "crate::runner::gamma";
#[cfg(test)] mod tests { use crate::runner::gamma; }
''')
        config = {"shared_plumbing": [], "command_facades": ["beta"], "core_modules": ["alpha", "gamma"], "allowed_edges": {"alpha": ["beta", "gamma"]}}
        path = root / "config/runner-boundaries.json"
        def save():
            path.write_text(json.dumps(config))
        save()
        assert not check(root)
        alpha.write_text("use super::exported;\n")
        assert check(root) == ["stale edge: alpha -> gamma"]
        alpha.write_text('pub(in crate::runner::gamma) fn f() {}\n// crate::runner::gamma\nconst S: &str = "crate::runner::gamma";\n#[cfg(test)] mod tests { use crate::runner::gamma; }\nuse super::beta;\nuse super::super::gamma;\n')
        assert check(root) == ["stale edge: alpha -> gamma"]
        config["allowed_edges"] = {"alpha": ["beta"]}
        save()
        assert not check(root)
        alpha.write_text(alpha.read_text() + "use crate::runner::{gamma::thing};\n")
        assert check(root) == ["new edge: alpha -> gamma"]
        # A leaf, a mod.rs and an inline module have different depths.
        alpha.write_text("use super::beta;\n")
        nested = runner / "alpha"
        nested.mkdir()
        leaf = nested / "leaf.rs"
        leaf.write_text("use super::super::{gamma, exported};\n")
        assert check(root) == ["new edge: alpha -> gamma"]
        leaf.write_text("use super::gamma;\n")
        assert not check(root)
        leaf.write_text("use super::{super::{gamma, exported}};\n")
        assert check(root) == ["new edge: alpha -> gamma"]
        leaf.write_text("use super::{super::super::gamma};\n")
        assert not check(root)
        leaf.write_text("mod inner { fn f() { super::super::super::gamma::f(); } }\n")
        assert check(root) == ["new edge: alpha -> gamma"]
        leaf.write_text("mod inner { use super::super::gamma; }\n")
        assert not check(root)
        deep = nested / "deep"
        deep.mkdir()
        (deep / "mod.rs").write_text("use super::super::gamma;\n")
        assert check(root) == ["new edge: alpha -> gamma"]
        (deep / "mod.rs").write_text("use super::gamma;\n")
        assert not check(root)
        leaf.write_text("use super::super::gamma;\n")
        assert check(root) == ["new edge: alpha -> gamma"]
        (runner / "tests").mkdir()
        (runner / "tests/ignored.rs").write_text("use crate::runner::gamma;")
        (runner / "test_support.rs").write_text("use crate::runner::gamma;")
        assert check(root) == ["new edge: alpha -> gamma"]
    print("[ok] runner boundaries self-test")


def main():
    try:
        if sys.argv[1:] == ["--self-test"]:
            self_test()
            return 0
        if sys.argv[1:]:
            raise ValueError("usage: check-runner-boundaries.py [--self-test]")
        findings = check(ROOT)
        for finding in findings:
            print(f"[fail] {finding}", file=sys.stderr)
        if not findings:
            print("[ok] runner boundaries")
        return bool(findings)
    except (OSError, ValueError, AssertionError) as error:
        print(f"[fail] {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
