"""Run verified guest execs and copies on a private filesystem for Docker fixtures."""

import base64
import os
import pathlib
import re
import shutil
import stat
import subprocess
import sys


ROOT = pathlib.Path(os.environ["FAKE_GUEST_ROOT"]).resolve()
PATHS = re.compile(
    r"(?<![\w./-])(?=/(?:run/(?:effigy\b|\.effigy-publication-)|"
    r"usr/local/bin\b|tmp/effigy-host-|proc/sys/kernel/random/boot_id|lib(?:64)?/))"
)


def checked_path(path):
    path = pathlib.Path(path)
    # Check the parent because link and rename operate on the final name.
    assert path.is_absolute() and path.parent.resolve().is_relative_to(ROOT), path
    return path


def guest_utility(name, args):
    """Adapt Linux utilities and guest root ownership to the unprivileged host."""
    args = [arg for arg in args if arg != "--"]
    if name == "base64":
        assert args == ["-d"], args
        base64.decode(sys.stdin.buffer, sys.stdout.buffer)
    elif name == "stat":
        flag, fmt, path = args
        assert flag == "-c", args
        path = checked_path(path)
        mode = f"{stat.S_IMODE(path.stat().st_mode):o}"
        if path.is_dir():
            seal = path / ".fixture-mode"
            if seal.is_file():
                mode = seal.read_text()
        print({"%a": mode, "%u:%a": f"0:{mode}"}[fmt])
    elif name == "chmod":
        mode, path = args
        path = checked_path(path)
        if path.is_dir() and mode in ("0555", "555"):
            # Keep the host directory writable while exposing the guest seal.
            (path / ".fixture-mode").write_text("555")
        else:
            path.chmod(int(mode, 8))
    elif name == "ln":
        flag, source, target = args
        target = checked_path(target)
        if flag == "-s":
            target.symlink_to(checked_path(source))
        else:
            assert flag == "-T", args
            os.link(checked_path(source), target)
    elif name == "mv":
        flag, source, target = args
        assert flag in ("-f", "-Tf"), args
        os.replace(checked_path(source), checked_path(target))
    else:
        raise AssertionError(name)


def run_script(script, fault_dir):
    if script.startswith("set -eu\npatch_alias()"):
        return 0
    if fault_dir and (fault_dir / "fake-guest-identity-absent").is_file():
        if script.lstrip().startswith("boot=$(cat "):
            return 0
    for path in ("run", "tmp", "usr/local/bin", "proc/sys/kernel/random", "lib"):
        (ROOT / path).mkdir(parents=True, exist_ok=True)
    (ROOT / "lib/libc.so.6").touch()
    boot = ROOT / "proc/sys/kernel/random/boot_id"
    boot.write_text(os.environ["FAKE_GUEST_BOOT_ID"] + "\n")

    # Execute the production script with its paths rooted in the fixture. Stop
    # the directory walk at the fake root, instead of inspecting host ancestors.
    assert re.fullmatch(r"[\w./-]+", str(ROOT)), ROOT
    script = PATHS.sub(str(ROOT), script)
    script = script.replace(
        '[ -n "$1" ] || return 0',
        '[ -n "$1" ] && [ "$1" != "$FAKE_GUEST_ROOT" ] || return 0',
    )
    shims = r'''
fixture_utility() { "$FAKE_GUEST_PYTHON" "$FAKE_GUEST_SCRIPT" utility "$@"; }
uname() { [ "$1" = -m ] && printf 'x86_64\n'; }
chown() { :; }
mkdir() {
    if [ "$1" = -m ] && [ "$2" = 0555 ]; then
        command mkdir -m 0755 -- "$4" && chmod 0555 "$4"
    else
        command mkdir "$@"
    fi
}
'''
    for name in ("stat", "chmod", "ln", "mv", "base64"):
        shims += f'{name}() {{ fixture_utility {name} "$@"; }}\n'
    env = dict(os.environ, FAKE_GUEST_ROOT=str(ROOT),
               FAKE_GUEST_PYTHON=sys.executable, FAKE_GUEST_SCRIPT=__file__)
    output = subprocess.run(
        ["sh", "-s"], input=(shims + script).encode(), stdout=subprocess.PIPE,
        stderr=subprocess.PIPE, env=env,
    )
    sys.stdout.buffer.write(output.stdout.replace(os.fsencode(ROOT), b""))
    sys.stderr.buffer.write(output.stderr.replace(os.fsencode(ROOT), b""))
    return output.returncode


def verify_target(target):
    assert re.fullmatch(r"[0-9a-f]{64}", target), target
    expected = os.environ.get("FAKE_GUEST_CONTAINER_ID")
    assert expected is None or target == expected, target


def main(args):
    action, *args = args
    if action == "utility":
        guest_utility(args[0], args[1:])
        return 0
    fault_root = os.environ.get("FAKE_GUEST_COPY_FAULT_DIR")
    fault_dir = pathlib.Path(fault_root) if fault_root else None
    if action == "cp":
        source, destination = args
        target, path = destination.split(":", 1)
        verify_target(target)
        assert path.startswith(("/run/.effigy-publication-", "/tmp/effigy-host-")), path
        if fault_dir and (fault_dir / "guest-drop-copy").is_file():
            return 0
        stage = checked_path(ROOT / path.lstrip("/"))
        stage.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(source, stage)
        if fault_dir and (fault_dir / "guest-tamper-copy").is_file():
            with stage.open("ab") as file:
                file.write(b"tampered\n")
        return 0
    assert action == "exec", args
    interactive = False
    while args[0].startswith("-"):
        flag, *args = args
        if flag == "-i":
            interactive = True
        else:
            assert flag in ("-u", "--user") and args.pop(0) == "0", flag
    target, shell, login, script = args
    verify_target(target)
    assert (shell, login) == ("sh", "-lc"), args
    commit = script == "exec sh -s # commit workspace publication"
    assert interactive == commit, args
    if commit:
        script = sys.stdin.read()
        assert script.startswith("publish() {\n"), "missing guest publication stdin"
    elif not (PATHS.search(script) or script.startswith("set -eu\npatch_alias()")):
        raise AssertionError("unmodeled guest preparation command: " + repr(script))
    return run_script(script, fault_dir)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
