#!/usr/bin/env python3
"""Keep production `src/runner/` JSON typed and every schema ID registered.

Two ratchets over production runner code:

- every `effigy.<name>.v<N>` schema literal is indexed, listed as an internal
  wire format, or ratcheted as an unindexed CLI schema; and
- hand-built `json!(` and `.as_object_mut()` payloads can only shrink.
"""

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

SCHEMA = re.compile(r"effigy\.[a-z][a-z0-9-]*(?:\.[a-z][a-z0-9-]*)*\.v[0-9]+")
AD_HOC = re.compile(r"\bjson!\s*[\(\[\{]|\.as_object_mut\(\)")
CONFIG_KEYS = {"ad_hoc_json_files", "internal_wire_schemas", "unindexed_cli_schemas"}


def is_test_file(runner, path):
    rel = path.relative_to(runner)
    stem = path.stem
    return (
        "tests" in rel.parts
        or stem in ("tests", "test_support")
        or stem.startswith("test_")
        or stem.endswith(("_test", "_tests"))
    )


def production_files(root):
    runner = root / "src/runner"
    for path in sorted(runner.rglob("*.rs")):
        if not is_test_file(runner, path):
            yield path


def production_source(path):
    return boundary._production_view(path.read_text())


def scan(root):
    """Return (schema IDs in production runner code, ad-hoc json counts per file)."""
    schemas = set()
    counts = {}
    for path in production_files(root):
        view = production_source(path)
        schemas.update(SCHEMA.findall(view))
        count = len(AD_HOC.findall(boundary._mask_literals(view)))
        if count:
            counts[path.relative_to(root).as_posix()] = count
    return schemas, counts


def unique_object(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError(f"duplicate config key: {key}")
        result[key] = value
    return result


def load_json(path):
    return json.loads(path.read_text(), object_pairs_hook=unique_object)


def sorted_unique(value, label):
    if not isinstance(value, list) or any(not isinstance(item, str) for item in value):
        raise ValueError(f"{label} must be a list of strings")
    if value != sorted(set(value)):
        raise ValueError(f"{label} must be sorted and unique")
    return set(value)


def check(root):
    schemas, counts = scan(root)
    index = load_json(root / "docs/knowledge/contracts/json-schema-index.json")
    indexed = set(index.get("payload_schemas", {}))
    for entry in index.get("schemas", []):
        indexed.add(entry["schema"])
        if "payload_schema" in entry:
            indexed.add(entry["payload_schema"])
    config = load_json(root / "config/json-contracts-ratchet.json")
    if not isinstance(config, dict) or set(config) != CONFIG_KEYS:
        raise ValueError(f"config must contain exactly: {', '.join(sorted(CONFIG_KEYS))}")
    internal = sorted_unique(config["internal_wire_schemas"], "internal_wire_schemas")
    unindexed = sorted_unique(config["unindexed_cli_schemas"], "unindexed_cli_schemas")
    caps = config["ad_hoc_json_files"]
    if not isinstance(caps, dict) or list(caps) != sorted(caps):
        raise ValueError("ad_hoc_json_files must be a sorted map")
    for path, cap in caps.items():
        if not isinstance(cap, int) or isinstance(cap, bool) or cap < 1:
            raise ValueError(f"ad_hoc_json_files.{path}: cap must be a positive integer")

    findings = []
    for left, right, label in (
        (indexed, internal, "indexed and internal_wire_schemas"),
        (indexed, unindexed, "indexed and unindexed_cli_schemas"),
        (internal, unindexed, "internal_wire_schemas and unindexed_cli_schemas"),
    ):
        for schema in sorted(left & right):
            findings.append(f"{schema} is listed in both {label}")
    for schema in sorted(schemas - indexed - internal - unindexed):
        findings.append(
            f"unclassified schema {schema}: index it in docs/knowledge/contracts/json-schema-index.json "
            "or classify it in config/json-contracts-ratchet.json"
        )
    for schema in sorted((internal | unindexed) - schemas):
        findings.append(f"stale schema {schema}: no longer a literal in production src/runner")

    for path, cap in sorted(caps.items()):
        actual = counts.get(path, 0)
        if actual == 0:
            findings.append(f"stale ad-hoc json cap {path}: listed with cap {cap} but has no production json!( or .as_object_mut()")
        elif actual > cap:
            findings.append(f"{path} exceeds its ad-hoc json cap: {actual} > {cap}")
        elif actual < cap:
            findings.append(f"stale ad-hoc json cap {path}: cap {cap} is above the actual {actual}; lower it")
    for path, actual in sorted(counts.items()):
        if path not in caps:
            findings.append(f"{path} introduces {actual} production json!( or .as_object_mut() call(s) outside the ratchet")
    return findings


CONFIG_TEMPLATE = {
    "ad_hoc_json_files": {"src/runner/legacy.rs": 1},
    "internal_wire_schemas": ["effigy.internal.v1"],
    "unindexed_cli_schemas": ["effigy.legacy.v1"],
}
INDEX_TEMPLATE = {
    "version": 1,
    "generated_by": "manual",
    "payload_schemas": {"effigy.indexed.v1": "payload-schemas/effigy.indexed.v1.json"},
    "schemas": [{"schema": "effigy.indexed.v1", "schema_version": 1, "command": "effigy --json x", "surface": "test", "status": "active"}],
}


def write_fixture(root, config, index=INDEX_TEMPLATE, files=None):
    (root / "src/runner").mkdir(parents=True, exist_ok=True)
    (root / "config").mkdir(parents=True, exist_ok=True)
    (root / "docs/knowledge/contracts").mkdir(parents=True, exist_ok=True)
    (root / "config/json-contracts-ratchet.json").write_text(json.dumps(config))
    (root / "docs/knowledge/contracts/json-schema-index.json").write_text(json.dumps(index))
    base = {
        "src/runner/legacy.rs": (
            '// effigy.comment.v9 and json!({}) in a comment do not count.\n'
            'const INDEXED: &str = "effigy.indexed.v1";\n'
            'const INTERNAL: &str = "effigy.internal.v1";\n'
            'const LEGACY: &str = "effigy.legacy.v1";\n'
            'fn build() -> serde_json::Value { serde_json::json!({"a": 1}) }\n'
            '#[cfg(test)]\n'
            'mod tests_inline {\n'
            '    const T: &str = "effigy.cfg.v1";\n'
            '    fn f() { let _ = serde_json::json!({}); }\n'
            '}\n'
        ),
        "src/runner/tests.rs": 'const T: &str = "effigy.test_only.v1"; fn f() { let _ = json!({}); }\n',
    }
    for relative, text in {**base, **(files or {})}.items():
        target = root / relative
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(text)


def self_test():
    def findings_for(config=CONFIG_TEMPLATE, index=INDEX_TEMPLATE, files=None):
        with tempfile.TemporaryDirectory(prefix="json-contracts-") as tmp:
            root = Path(tmp)
            write_fixture(root, config, index, files)
            return check(root)

    def config_with(**changes):
        config = json.loads(json.dumps(CONFIG_TEMPLATE))
        config.update(changes)
        return config

    assert findings_for() == [], findings_for()

    found = findings_for(files={"src/runner/new.rs": 'const N: &str = "effigy.foo.v1";\n'})
    assert found == ["unclassified schema effigy.foo.v1: index it in docs/knowledge/contracts/json-schema-index.json or classify it in config/json-contracts-ratchet.json"], found

    # A row may name a payload schema before payload_schemas lists it.
    payload_index = json.loads(json.dumps(INDEX_TEMPLATE))
    payload_index["schemas"][0]["payload_schema"] = "effigy.payload-only.v1"
    found = findings_for(index=payload_index, files={"src/runner/new.rs": 'const P: &str = "effigy.payload-only.v1";\n'})
    assert found == [], found

    found = findings_for(config=config_with(internal_wire_schemas=["effigy.gone.v1", "effigy.internal.v1"]))
    assert found == ["stale schema effigy.gone.v1: no longer a literal in production src/runner"], found

    found = findings_for(config=config_with(unindexed_cli_schemas=["effigy.indexed.v1", "effigy.legacy.v1"]))
    assert found == ["effigy.indexed.v1 is listed in both indexed and unindexed_cli_schemas"], found

    found = findings_for(files={"src/runner/new.rs": "fn f() { let _ = serde_json::json!({\"a\": 1}); }\n"})
    assert found == ["src/runner/new.rs introduces 1 production json!( or .as_object_mut() call(s) outside the ratchet"], found

    found = findings_for(files={"src/runner/new.rs": "fn f(v: &mut serde_json::Value) { v.as_object_mut(); }\n"})
    assert found == ["src/runner/new.rs introduces 1 production json!( or .as_object_mut() call(s) outside the ratchet"], found

    found = findings_for(config=config_with(ad_hoc_json_files={"src/runner/legacy.rs": 5}))
    assert found == ["stale ad-hoc json cap src/runner/legacy.rs: cap 5 is above the actual 1; lower it"], found

    found = findings_for(config=config_with(ad_hoc_json_files={"src/runner/gone.rs": 2, "src/runner/legacy.rs": 1}))
    assert found == ["stale ad-hoc json cap src/runner/gone.rs: listed with cap 2 but has no production json!( or .as_object_mut()"], found

    found = findings_for(config=config_with(ad_hoc_json_files={"src/runner/legacy.rs": 1}), files={"src/runner/legacy.rs": (
        'const INDEXED: &str = "effigy.indexed.v1";\n'
        'const INTERNAL: &str = "effigy.internal.v1";\n'
        'const LEGACY: &str = "effigy.legacy.v1";\n'
        'fn build() { let _ = serde_json::json!({}); let _ = serde_json::json!({}); }\n'
    )})
    assert found == ["src/runner/legacy.rs exceeds its ad-hoc json cap: 2 > 1"], found

    print("[ok] json contracts self-test")


def main():
    try:
        if sys.argv[1:] == ["--self-test"]:
            self_test()
            return 0
        if sys.argv[1:]:
            raise ValueError("usage: check-json-contracts.py [--self-test]")
        findings = check(ROOT)
        for finding in findings:
            print(f"[fail] {finding}", file=sys.stderr)
        if not findings:
            print("[ok] json contracts")
        return bool(findings)
    except (OSError, ValueError, AssertionError, KeyError) as error:
        print(f"[fail] {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
