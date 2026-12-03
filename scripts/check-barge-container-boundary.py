#!/usr/bin/env python3
"""Guard the production source boundary around Barge's container adapters."""

from __future__ import annotations

import re
import sys
import tempfile
from collections import defaultdict
from pathlib import Path


REPO_ROOT = Path(__file__).resolve().parents[1]

_RAW_STRING_START = re.compile(r"(?:br|r)(?P<hashes>#{0,})\"")
_CHAR_LITERAL = re.compile(r"'(?:\\.|[^'\\])'")
_CFG_ATTRIBUTE = re.compile(r"#\s*\[\s*cfg\s*\(")
_RUST_STRING = r'(?:br|r)?#*"(?:[^"\\]|\\.)*"'


def _skip_literal(source: str, index: int) -> int | None:
    """Return the end of a Rust string/character literal at index, if any."""
    raw = _RAW_STRING_START.match(source, index)
    if raw and (index == 0 or not (source[index - 1].isalnum() or source[index - 1] == "_")):
        closing = '"' + raw.group("hashes")
        end = source.find(closing, raw.end())
        return len(source) if end < 0 else end + len(closing)

    if source[index] == '"':
        cursor = index + 1
        while cursor < len(source):
            if source[cursor] == "\\":
                cursor += 2
            elif source[cursor] == '"':
                return cursor + 1
            else:
                cursor += 1
        return len(source)

    char_literal = _CHAR_LITERAL.match(source, index)
    if char_literal:
        return char_literal.end()
    return None


def _mask_comments(source: str) -> str:
    chars = list(source)
    index = 0
    while index < len(source):
        literal_end = _skip_literal(source, index)
        if literal_end is not None:
            index = literal_end
            continue
        if source.startswith("//", index):
            end = source.find("\n", index)
            end = len(source) if end < 0 else end
            for position in range(index, end):
                chars[position] = " "
            index = end
            continue
        if source.startswith("/*", index):
            cursor = index + 2
            depth = 1
            while cursor < len(source) and depth:
                if source.startswith("/*", cursor):
                    depth += 1
                    cursor += 2
                elif source.startswith("*/", cursor):
                    depth -= 1
                    cursor += 2
                else:
                    cursor += 1
            for position in range(index, cursor):
                if chars[position] != "\n":
                    chars[position] = " "
            index = cursor
            continue
        index += 1
    return "".join(chars)


def _mask_literals(source: str) -> str:
    chars = list(source)
    index = 0
    while index < len(source):
        literal_end = _skip_literal(source, index)
        if literal_end is None:
            index += 1
            continue
        for position in range(index, literal_end):
            if chars[position] != "\n":
                chars[position] = " "
        index = literal_end
    return "".join(chars)


def _matching_brace_end(source: str, opening: int) -> int:
    depth = 1
    index = opening + 1
    while index < len(source) and depth:
        literal_end = _skip_literal(source, index)
        if literal_end is not None:
            index = literal_end
        elif source[index] == "{":
            depth += 1
            index += 1
        elif source[index] == "}":
            depth -= 1
            index += 1
        else:
            index += 1
    return index


def _matching_paren_end(source: str, opening: int) -> int:
    depth = 1
    index = opening + 1
    while index < len(source) and depth:
        if source[index] == "(":
            depth += 1
        elif source[index] == ")":
            depth -= 1
        index += 1
    return index


def _cfg_arguments(expression: str) -> list[str]:
    arguments: list[str] = []
    depth = 0
    start = 0
    for index, char in enumerate(expression):
        if char == "(":
            depth += 1
        elif char == ")":
            depth -= 1
        elif char == "," and depth == 0:
            arguments.append(expression[start:index].strip())
            start = index + 1
    tail = expression[start:].strip()
    if tail:
        arguments.append(tail)
    return arguments


def _cfg_value_without_test(expression: str) -> bool | None:
    """Evaluate a cfg predicate with `test` false and other predicates unknown."""
    predicate = expression.strip()
    if predicate == "test":
        return False

    call = re.fullmatch(r"(all|any|not)\s*\((.*)\)", predicate, flags=re.DOTALL)
    if call:
        operator, contents = call.groups()
        arguments = _cfg_arguments(contents)
        if operator == "not":
            if len(arguments) != 1:
                return None
            value = _cfg_value_without_test(arguments[0])
            return None if value is None else not value
        values = [_cfg_value_without_test(argument) for argument in arguments]
        if operator == "all":
            if False in values:
                return False
            return True if all(value is True for value in values) else None
        if True in values:
            return True
        return False if all(value is False for value in values) else None

    return None


def _cfg_is_disabled_without_test(expression: str) -> bool:
    """Return whether a cfg predicate cannot match a production build.

    Only a definitely false result is safe to mask; unknown expressions can
    still be enabled in production.
    """
    return _cfg_value_without_test(expression) is False


def _cfg_item_end(source: str, index: int) -> int:
    parens = 0
    brackets = 0
    while index < len(source):
        literal_end = _skip_literal(source, index)
        if literal_end is not None:
            index = literal_end
            continue
        char = source[index]
        if char == "(":
            parens += 1
        elif char == ")":
            parens = max(0, parens - 1)
        elif char == "[":
            brackets += 1
        elif char == "]":
            brackets = max(0, brackets - 1)
        elif char == "{" and parens == 0 and brackets == 0:
            return _matching_brace_end(source, index)
        elif char == ";" and parens == 0 and brackets == 0:
            return index + 1
        index += 1
    return len(source)


def _production_view(source: str) -> str:
    """Mask comments and guaranteed test-only cfg items, preserving line numbers."""
    visible = _mask_comments(source)
    while True:
        syntax = _mask_literals(visible)
        search_at = 0
        masked_item = False
        while match := _CFG_ATTRIBUTE.search(syntax, search_at):
            opening = match.end() - 1
            closing = _matching_paren_end(syntax, opening)
            if closing <= opening or closing > len(syntax) or syntax[closing - 1] != ")":
                search_at = match.end()
                continue
            attribute_end = closing
            while attribute_end < len(syntax) and syntax[attribute_end].isspace():
                attribute_end += 1
            if attribute_end >= len(syntax) or syntax[attribute_end] != "]":
                search_at = match.end()
                continue
            attribute_end += 1
            expression = syntax[opening + 1 : closing - 1]
            if not _cfg_is_disabled_without_test(expression):
                search_at = attribute_end
                continue
            end = _cfg_item_end(visible, attribute_end)
            visible = (
                visible[: match.start()]
                + "".join("\n" if char == "\n" else " " for char in visible[match.start() : end])
                + visible[end:]
            )
            masked_item = True
            break
        if not masked_item:
            return visible


def _is_fixture(path: Path) -> bool:
    return (
        "tests" in path.parts
        or path.stem == "tests"
        or path.stem.startswith("test_")
        or path.stem.endswith("_test")
        or path.stem.endswith("_tests")
    )


def _program(literal: str) -> str:
    value = literal
    if value.startswith("br"):
        value = value[2:]
    elif value.startswith("r"):
        value = value[1:]
    quote = value.index('"')
    rendered = value[quote + 1 : value.rfind('"')]
    return rendered.replace("\\\\", "\\").replace("\\\"", '"').replace("\\n", "\n")


_RAW_CALLS: tuple[tuple[str, re.Pattern[str]], ...] = (
    (
        "Command::new",
        re.compile(
            r"\b(?:std::process::)?(?:Process)?Command\s*::\s*new\s*\(\s*(?P<literal>"
            + _RUST_STRING
            + r")"
        ),
    ),
    (
        "OsStr::new executable",
        re.compile(
            r"\b(?:[A-Za-z_]\w*::)*OsStr\s*::\s*new\s*\(\s*(?P<literal>"
            + _RUST_STRING
            + r")"
        ),
    ),
    (
        "run_command executable",
        re.compile(r"\brun_command\s*\(\s*(?P<literal>" + _RUST_STRING + r")"),
    ),
    (
        "resolve_host_program",
        re.compile(r"\bresolve_host_program\s*\(\s*(?P<literal>" + _RUST_STRING + r")"),
    ),
    (
        "resolve_host_cli_program",
        re.compile(r"\bresolve_host_cli_program\s*\(\s*(?P<literal>" + _RUST_STRING + r")"),
    ),
)


# Each allowance is a remaining adapter seam, with a per-file maximum so a
# second call in an already documented file still fails the gate. Reasons are
# repeated in the owning architecture note for reviewers and maintainers.
_ALLOWED_RAW_CALLS: dict[tuple[str, str, str], tuple[int, str]] = {
    ("Command::new", "src/runner/doctor_ports.rs", "docker"): (
        1,
        "bounded doctor query for the user's Docker context",
    ),
    ("Command::new", "src/runner/workspace_command/permissions_gnu_accept.rs", "colima"): (
        2,
        "create and remove the explicitly scoped GNU acceptance container",
    ),
    ("Command::new", "src/runner/container_command/workspace_artifact_builder.rs", "colima"): (
        1,
        "read the Colima VM kernel log after a suspected build OOM",
    ),
    ("Command::new", "src/runner/container_command/gateway_registration/mod.rs", "colima"): (
        1,
        "perform the confirmed profile restart during gateway recovery",
    ),
    ("OsStr::new executable", "src/runner/doctor_ports.rs", "colima"): (
        4,
        "bounded Colima health and profile diagnostics",
    ),
    ("OsStr::new executable", "src/runner/container_command/gateway_registration/mod.rs", "colima"): (
        3,
        "bounded Colima reachability checks around confirmed recovery",
    ),
    ("OsStr::new executable", "src/runner/exec_command/transport/colima.rs", "colima"): (
        1,
        "interactive Colima exec preserving the terminal transport",
    ),
    ("run_command executable", "src/runner/container_command/profile.rs", "colima"): (
        2,
        "profile CLI status and lifecycle operations not exposed by Barge",
    ),
    ("run_command executable", "src/runner/uninstall_command.rs", "colima"): (
        2,
        "uninstall inventory and profile removal commands",
    ),
    ("resolve_host_program", "src/runner/exec_command/transport/colima.rs", "colima"): (
        1,
        "resolved host executable for interactive Colima exec",
    ),
    ("resolve_host_cli_program", "crates/effigy-containers/src/colima.rs", "colima"): (
        1,
        "configure Barge's Colima adapter with Effigy's resolved executable",
    ),
    ("resolve_host_cli_program", "crates/effigy-containers/src/compose.rs", "docker"): (
        1,
        "configure Barge Compose with the resolved Docker executable",
    ),
    ("resolve_host_cli_program", "src/runner/container_command/support/runtime_commands.rs", "colima"): (
        2,
        "run bounded guest filesystem usage queries over Colima SSH",
    ),
}

_RUN_TARGET_LITERAL = re.compile(r'"run-targets\.json"')
_RUN_TARGET_READ = re.compile(
    r"\b(?:read_to_string|read_to_end|read|from_str|from_slice|from_reader)\s*\("
    r"|\b(?:File\s*::\s*open|OpenOptions\s*::\s*new)\s*\("
)
_RUN_TARGET_PROBE = "src/runner/container_command/barge_lifecycle.rs"
_PROFILE_LOCK_FILE = "crates/effigy-containers/src/colima.rs"
_SWEEP_LOCK_FILE = "src/runner/container_command/barge_leases.rs"
_PROFILE_LOCK_SYMBOL = re.compile(r"\bEFFIGY_PROFILE_LOCK_DIR\b")
_LOCK_MARKERS = (".effigy-profile-locks", ".effigy-sweep-locks", "container-sweep-locks")


def _line_number(source: str, offset: int) -> int:
    return source.count("\n", 0, offset) + 1


def _allowed_run_target_probe(relpath: str, line: str) -> bool:
    return relpath == _RUN_TARGET_PROBE and line.strip() == '"run-targets.json",'


def _allowed_profile_lock(relpath: str, line: str) -> bool:
    if relpath != _PROFILE_LOCK_FILE:
        return False
    return line.strip() == 'const EFFIGY_PROFILE_LOCK_DIR: &str = ".effigy-profile-locks";'


def _allowed_sweep_lock(relpath: str, line: str) -> bool:
    return relpath == _SWEEP_LOCK_FILE and ".with_lock_dir(" in line


def _allowed_profile_symbol(relpath: str, line: str) -> bool:
    if relpath != _PROFILE_LOCK_FILE:
        return False
    return (
        line.strip() == 'const EFFIGY_PROFILE_LOCK_DIR: &str = ".effigy-profile-locks";'
        or ".with_lock_dir(home.join(EFFIGY_PROFILE_LOCK_DIR))" in line
    )


def scan_tree(root: Path) -> list[str]:
    findings: list[str] = []
    raw_counts: dict[tuple[str, str, str], int] = defaultdict(int)
    raw_offsets: dict[tuple[str, str, str], list[tuple[str, int]]] = defaultdict(list)

    for top in ("src", "crates"):
        directory = root / top
        if not directory.is_dir():
            continue
        for source_path in sorted(directory.rglob("*.rs")):
            if _is_fixture(source_path.relative_to(root)):
                continue
            relpath = source_path.relative_to(root).as_posix()
            original = source_path.read_text(errors="replace")
            source = _production_view(original)
            lines = source.splitlines()

            for kind, pattern in _RAW_CALLS:
                for match in pattern.finditer(source):
                    program = _program(match.group("literal"))
                    binary = program.replace("\\", "/").rsplit("/", 1)[-1]
                    if binary not in {"colima", "docker", "nerdctl"}:
                        continue
                    key = (kind, relpath, binary)
                    raw_counts[key] += 1
                    raw_offsets[key].append((relpath, _line_number(source, match.start())))

            for match in _RUN_TARGET_LITERAL.finditer(source):
                line_number = _line_number(source, match.start())
                line = lines[line_number - 1] if line_number <= len(lines) else ""
                if not _allowed_run_target_probe(relpath, line):
                    findings.append(
                        f"{relpath}:{line_number}: run-targets.json must stay behind Barge's run_targets/run_resolve APIs"
                    )

            for marker in _LOCK_MARKERS:
                for match in re.finditer(re.escape(marker), source):
                    line_number = _line_number(source, match.start())
                    line = lines[line_number - 1] if line_number <= len(lines) else ""
                    allowed = (
                        _allowed_profile_lock(relpath, line)
                        if marker == ".effigy-profile-locks"
                        else _allowed_sweep_lock(relpath, line)
                        if marker == ".effigy-sweep-locks"
                        else False
                    )
                    if not allowed:
                        findings.append(
                            f"{relpath}:{line_number}: {marker} must be passed to Barge; Effigy must not create its lock"
                        )

            if relpath == _PROFILE_LOCK_FILE:
                for match in _PROFILE_LOCK_SYMBOL.finditer(source):
                    line_number = _line_number(source, match.start())
                    line = lines[line_number - 1] if line_number <= len(lines) else ""
                    if not _allowed_profile_symbol(relpath, line):
                        findings.append(
                            f"{relpath}:{line_number}: profile lock path may only configure Barge's Colima adapter"
                        )

            if relpath == _RUN_TARGET_PROBE:
                if not re.search(r"\.run_targets\s*\(", source):
                    findings.append(
                        f"{relpath}: missing Barge::run_targets() placement boundary"
                    )
                if not re.search(r"\.run_resolve\s*\(", source):
                    findings.append(
                        f"{relpath}: missing Barge run_resolve() placement boundary"
                    )
                if _RUN_TARGET_READ.search(source):
                    findings.append(
                        f"{relpath}: direct run-target file reads/parsing must stay behind Barge APIs"
                    )

    for key, count in sorted(raw_counts.items()):
        kind, relpath, binary = key
        allowance = _ALLOWED_RAW_CALLS.get(key)
        if allowance is None:
            findings.extend(
                f"{path}:{line}: raw {binary} invocation ({kind}) has no documented adapter allowance"
                for path, line in raw_offsets[key]
            )
        elif count > allowance[0]:
            path, line = raw_offsets[key][allowance[0]]
            findings.append(
                f"{path}:{line}: extra raw {binary} invocation ({kind}); allowance is {allowance[0]} site(s): {allowance[1]}"
            )

    return findings


def _self_test() -> int:
    current = scan_tree(REPO_ROOT)
    if current:
        print("[fail] current production tree does not pass the boundary scan", file=sys.stderr)
        for finding in current:
            print(finding, file=sys.stderr)
        return 1
    print("[ok] current production tree passes the boundary scan")

    with tempfile.TemporaryDirectory(prefix="effigy-barge-container-boundary-") as temporary:
        fixture_root = Path(temporary)
        (fixture_root / "src/runner").mkdir(parents=True)
        (fixture_root / "crates/rogue/src").mkdir(parents=True)
        (fixture_root / "src/runner/raw_spawn.rs").write_text(
            'fn bypass() { let _ = std::process::Command::new("nerdctl"); }\n'
        )
        (fixture_root / "src/runner/raw_targets.rs").write_text(
            'fn bypass(path: &str) { let _ = std::fs::read_to_string("run-targets.json"); }\n'
        )
        (fixture_root / "src/runner/container_command").mkdir(parents=True)
        (fixture_root / "src/runner/container_command/barge_lifecycle.rs").write_text(
            'fn bypass(barge: &Barge, root: &Path) {\n'
            '    let _ = barge.run_targets();\n'
            '    let _ = barge.run_resolve();\n'
            '    let path = root.join(\n'
            '        "run-targets.json",\n'
            '    );\n'
            '    let _ = std::fs::read_to_string(path);\n'
            '}\n'
        )
        (fixture_root / "crates/rogue/src/sweep.rs").write_text(
            'fn bypass() { let path = ".effigy-sweep-locks"; let _ = std::fs::OpenOptions::new().create(true).open(path); }\n'
        )
        (fixture_root / "src/runner/configuration_cases.rs").write_text(
            '#[cfg(test)]\n'
            'fn test_only_fixture() { let _ = std::process::Command::new("docker"); }\n'
            '#[cfg(all(test, feature = "fixture"))]\n'
            'fn compound_test_fixture() { let _ = std::process::Command::new("colima"); }\n'
            '#[cfg(not(test))]\n'
            'fn not_test_bypass() { let _ = std::process::Command::new("docker"); }\n'
            '#[cfg(any(test, feature = "fixture"))]\n'
            'fn mixed_bypass() { let _ = std::process::Command::new("nerdctl"); }\n'
        )
        fixture_findings = scan_tree(fixture_root)
        required = (
            "raw nerdctl invocation",
            "raw docker invocation",
            "run-targets.json",
            "direct run-target file reads/parsing",
            ".effigy-sweep-locks",
        )
        missing = [needle for needle in required if not any(needle in finding for finding in fixture_findings)]
        if missing:
            print(
                "[fail] negative fixture did not reject: " + ", ".join(missing),
                file=sys.stderr,
            )
            for finding in fixture_findings:
                print(finding, file=sys.stderr)
            return 1
        production_cfg_findings = [
            finding for finding in fixture_findings if "configuration_cases.rs" in finding
        ]
        if not any("raw docker invocation" in finding for finding in production_cfg_findings):
            print("[fail] cfg(not(test)) production code escaped the boundary scan", file=sys.stderr)
            return 1
        if not any("raw nerdctl invocation" in finding for finding in production_cfg_findings):
            print("[fail] cfg(any(test, feature = ...)) production-capable code escaped the boundary scan", file=sys.stderr)
            return 1
        if any("raw colima invocation" in finding for finding in production_cfg_findings):
            print("[fail] cfg(all(test, ...)) test-only code was scanned as production", file=sys.stderr)
            return 1
        print("[ok] negative fixture rejects raw CLI, placement parsing and lock creation")
        print("[ok] test-only cfg items are excluded; production-capable cfg items are scanned")
    return 0


def main() -> int:
    if sys.argv[1:] == ["--self-test"]:
        return _self_test()
    if sys.argv[1:]:
        print("usage: check-barge-container-boundary.py [--self-test]", file=sys.stderr)
        return 2

    findings = scan_tree(REPO_ROOT)
    if findings:
        print("[fail] Barge container boundary")
        for finding in findings:
            print(finding)
        print(
            "Route runtime work through Barge, or add a documented single-site adapter allowance in "
            "scripts/check-barge-container-boundary.py and docs/knowledge/architecture/020-container-infrastructure-design.md."
        )
        return 1

    print("[ok] raw container CLI calls stay within documented adapter seams")
    print("[ok] run-target placement stays behind Barge APIs")
    print("[ok] container profile and sweep locks stay owned by Barge")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
