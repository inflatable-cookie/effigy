#!/usr/bin/env python3
"""Private binary proof: foreground commands, live views and hook custody."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
import json
import os
from pathlib import Path
import signal
import sqlite3
import subprocess
import sys
import tempfile
import time

binary = Path(sys.argv[1]).resolve()


def frame(value, schema):
    if isinstance(value, dict):
        if value.get("schema") == schema:
            return value
        for child in value.values():
            found = frame(child, schema)
            if found is not None:
                return found
    if isinstance(value, list):
        for child in value:
            found = frame(child, schema)
            if found is not None:
                return found
    return None


with tempfile.TemporaryDirectory(prefix="q010-foreground-") as temporary:
    base = Path(temporary).resolve()
    home = base / "home"
    home.mkdir()
    env = dict(os.environ, HOME=str(home), NO_COLOR="1", EFFIGY_TEST_BIN=str(binary))
    # The installed selector owns host admission. Fixture CLI children start
    # independent private runs; explicit tests below supply their own hook.
    for name in ["EFFIGY_ADMITTED", "EFFIGY_ADMISSION_HOOK", "EFFIGY_ADMISSION_HOOK_TIMEOUT_MS",
                 "EFFIGY_CUSTODY_NONCE", "EFFIGY_PROBE_NONCE",
                 "EFFIGY_MANAGED_RUN_TOKEN", "EFFIGY_LOCK_WAIT_MS"]:
        env.pop(name, None)
    projects = []
    for index in range(3):
        project = base / f"checkout-{index}"
        project.mkdir()
        (project / ".git").mkdir()
        text = "\n".join(f'[tasks.short{i}]\nrun = "printf short-{i}"' for i in range(8))
        text += '''
[tasks.diagnostics]
run = [{task = "tasks"}, {task = "help test"}]
[tasks.sequence]
run = [{run = "printf first"}, {task = "short0"}, {run = "printf last"}]
[tasks.outer]
admission = "heavy"
run = "\\\"$EFFIGY_TEST_BIN\\\" inner"
[tasks.inner]
admission = "heavy"
run = "touch inner.txt"
[tasks.hold]
admission = "heavy"
run = "touch ready; sleep 300"
[tasks.nested]
run = "\\\"$EFFIGY_TEST_BIN\\\" short1"
[tasks.test_ref]
run = [{task = "test local"}]
[tasks.outer_test]
admission = "heavy"
run = "\\\"$EFFIGY_TEST_BIN\\\" test heavy"
[tasks.test_loop]
run = [{task = "test loop"}]
[test.suites.local]
run = [{run = "printf suite"}, {task = "short0"}]
[test.suites.heavy]
default = false
run = [{task = "inner"}]
[test.suites.loop]
default = false
run = [{task = "test_loop"}]
[test.suites.hold]
default = false
run = "touch suite-ready; sleep 300"
'''
        (project / "effigy.toml").write_text(text)
        projects.append(project)

    def run(project, *args, extra=None, success=True):
        result = subprocess.run([str(binary), *args], cwd=project, env=env | (extra or {}),
                                capture_output=True, text=True, timeout=30)
        assert (result.returncode == 0) == success, (args, result.returncode, result.stdout, result.stderr)
        return result

    def assert_foreground_journals():
        databases = set()
        terminal_count = 0
        for project in projects:
            assert not list((project / ".git").iterdir()), "foreground minted Git identity"
            state = project / ".effigy/state"
            assert not (state / "runs").exists()
            assert not (state / "objects").exists()
            journal = state / "kernel.db"
            assert journal.is_file(), "foreground settlement did not create its checkout journal"
            databases.update(state / f"kernel.db{suffix}" for suffix in ("", "-shm", "-wal"))
            # A query-only reader still needs to open a cold WAL index.
            with closing(sqlite3.connect(f"{journal.as_uri()}?mode=rw", uri=True)) as db:
                db.execute("PRAGMA query_only = ON")
                terminal_count += db.execute("SELECT count(*) FROM foreground_terminals").fetchone()[0]
                for table in ("runs", "logs", "objects"):
                    assert db.execute(f"SELECT count(*) FROM {table}").fetchone() == (0,), table
        assert not set(base.rglob("*.db*")) - databases, "foreground opened another database"
        assert not list(home.iterdir()), "foreground initialized machine state"
        return terminal_count

    def terminal(project, run_id):
        result = run(project, "run", "status", run_id, "--json")
        row = frame(json.loads(result.stdout), "effigy.run.v1")["run"]
        assert row["evidence_source"] == "foreground-terminal-record.v1", row
        return row

    started = time.monotonic()
    with ThreadPoolExecutor(max_workers=24) as pool:
        futures = [pool.submit(run, project, f"short{i}") for project in projects for i in range(8)]
        for future in futures:
            future.result()
    assert assert_foreground_journals() == 24
    for project in projects:
        run(project, "sequence")
        run(project, "diagnostics")
        before = {str(path.relative_to(project)): path.read_bytes()
                  for path in project.rglob("*") if path.is_file()}
        run(project, "test", "--plan")
        run(project, "test", "--help")
        after = {str(path.relative_to(project)): path.read_bytes()
                 for path in project.rglob("*") if path.is_file()}
        assert after == before, "builtin test plan/help changed runtime files"
        run(project, "test", "local")
        run(project, "test_ref")
        run(project, "test", "loop", success=False)
    assert_foreground_journals()
    concurrent_seconds = round(time.monotonic() - started, 3)

    project = projects[0]
    hook = project / "hook.sh"
    hook.write_text('''#!/bin/sh
printf '%s\\n' "$$" >> hook-pids
echo admit
exec sleep 300
''')
    hook_env = {"EFFIGY_ADMISSION_HOOK": f"/bin/sh '{hook}'"}
    run(project, "outer", extra=hook_env)
    count = len((project / "hook-pids").read_text().splitlines())
    assert count == 1, "nested heavy task queued twice"
    run(project, "outer_test", extra=hook_env)
    assert len((project / "hook-pids").read_text().splitlines()) == count + 1, "suite worker acquired another heavy slot"
    assert (project / "inner.txt").exists()
    assert_foreground_journals()

    child = subprocess.Popen([str(binary), "hold"], cwd=project, env=env | hook_env,
                             stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    try:
        deadline = time.monotonic() + 10
        while not (project / "ready").exists():
            assert child.poll() is None, child.communicate()
            assert time.monotonic() < deadline, "foreground workload did not start"
            time.sleep(0.02)
        result = run(project, "tasks", "status", "hold", "--json")
        view = frame(json.loads(result.stdout), "effigy.tasks-status.v3")
        assert view and view["state"] == "running", result.stdout
        current = view["current"]
        assert current["evidence_source"] == "live-foreground"
        assert current["pid"] == child.pid
        assert current["phase"] is None and current["started_at_epoch_ms"] is None
        assert current["profile"] is None and view["history"] == [] and view["latest"] is None
        run_id = current["run_id"]
        result = run(project, "runs", "--json")
        listing = frame(json.loads(result.stdout), "effigy.runs.v1")
        assert listing["coverage"]["complete"] and not listing["coverage"]["omitted"], listing
        live = [row for row in listing["runs"] if row["run_id"] == run_id]
        assert len(live) == 1 and live[0]["pid"] == child.pid, listing
        assert live[0]["evidence_source"] == "live-foreground" and live[0]["exit_code"] is None
        result = run(project, "run", "status", run_id, "--json")
        generic = frame(json.loads(result.stdout), "effigy.run.v1")["run"]
        assert generic["state"] == "running" and generic["pid"] == child.pid, generic
        result = run(project, "run", "logs", run_id, "--follow", "--json")
        logs = frame(json.loads(result.stdout), "effigy.run.logs.v1")
        assert not logs["logs_available"] and logs["reason"] == "foreground-no-retained-log", logs
        assert_foreground_journals()
        hook_pid = int((project / "hook-pids").read_text().splitlines()[-1])
        # This is the exact hook spawned by our owned fixture invocation.
        os.kill(hook_pid, signal.SIGKILL)
        out, err = child.communicate(timeout=15)
        assert child.returncode != 0 and "admission" in err, (out, err)
    finally:
        if child.poll() is None:
            child.terminate()
            child.communicate(timeout=30)
    result = run(project, "tasks", "status", "hold", "--json")
    view = frame(json.loads(result.stdout), "effigy.tasks-status.v3")
    assert view["state"] == "not-recorded" and view["current"] is None, view
    hook_loss = terminal(project, run_id)
    assert hook_loss["state"] in {"failed", "cancelled", "interrupted"}, hook_loss
    # Q-011: a nested invocation is ordinary, so a child run from a foreground
    # task retains its own terminal evidence. The durable
    # variant (a `--run-id` child that journals in its own checkout) is
    # `cli_integration::secrets_hook_admission_cli_tests::an_undeclared_late_durable_child_runs_and_journals`.
    nested = run(project, "nested")
    assert "short-1" in nested.stdout, nested.stdout
    assert_foreground_journals()
    # Stop a separate foreground owner through its fresh gate identity and
    # read the cancellation the owner recorded.
    (project / "ready").unlink()
    child = subprocess.Popen([str(binary), "hold"], cwd=project, env=env,
                             stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    try:
        deadline = time.monotonic() + 10
        while not (project / "ready").exists():
            assert child.poll() is None, child.communicate()
            assert time.monotonic() < deadline, "stop workload did not start"
            time.sleep(0.02)
        result = run(project, "tasks", "status", "hold", "--json")
        run_id = frame(json.loads(result.stdout), "effigy.tasks-status.v3")["current"]["run_id"]
        result = run(project, "run", "stop", run_id, "--wait-ms", "10000", "--json")
        stopped = frame(json.loads(result.stdout), "effigy.run.v1")
        assert stopped["stop"] == "signalled-owner" and stopped["custody"] == "released", stopped
        child.communicate(timeout=15)
        cancelled = terminal(project, run_id)
        assert cancelled["state"] == "cancelled" and cancelled["signal"] == signal.SIGTERM, cancelled
        assert_foreground_journals()
    finally:
        if child.poll() is None:
            child.terminate()
            child.communicate(timeout=30)
    # Replacing Git metadata writes nothing and refuses nothing (Q-011): a
    # checkout is identified by its canonical path, so a recreated `.git`
    # neither stops a live foreground owner nor records a generation.
    project = projects[2]
    child = subprocess.Popen([str(binary), "hold"], cwd=project, env=env,
                             stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    try:
        deadline = time.monotonic() + 10
        while not (project / "ready").exists():
            assert child.poll() is None, child.communicate()
            assert time.monotonic() < deadline, "replacement workload did not start"
            time.sleep(0.02)
        (project / ".git").rename(project / "git-retired")
        (project / ".git").mkdir()
        time.sleep(0.5)
        assert child.poll() is None, (
            "replacing Git metadata stopped a live foreground owner", child.communicate())
        view = frame(json.loads(run(project, "tasks", "status", "hold", "--json").stdout),
                     "effigy.tasks-status.v3")
        assert view["state"] == "running" and view["current"]["pid"] == child.pid, view
        assert not list((project / ".git").iterdir()), "replacing Git metadata recorded a generation"
        assert_foreground_journals()
    finally:
        if child.poll() is None:
            # The owner is ours; end it and let the CLI settle its own custody.
            child.terminate()
            out, err = child.communicate(timeout=30)
            print(f"owned replacement owner exit={child.returncode}")
    run(project, "short0")
    project = projects[1]
    child = subprocess.Popen([str(binary), "test", "hold"], cwd=project, env=env,
                             stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    try:
        deadline = time.monotonic() + 10
        while not (project / "suite-ready").exists():
            assert child.poll() is None, child.communicate()
            assert time.monotonic() < deadline, "builtin suite did not start"
            time.sleep(0.02)
        result = run(project, "runs", "--json")
        listing = frame(json.loads(result.stdout), "effigy.runs.v1")
        owned = [row for row in listing["runs"] if row["task"] == "effigy test" and row.get("pid") == child.pid]
        assert len(owned) == 1, listing
        run(project, "run", "stop", owned[0]["run_id"], "--wait-ms", "10000", "--json")
        child.communicate(timeout=15)
    finally:
        if child.poll() is None:
            child.terminate()
            child.communicate(timeout=30)
    foreground_terminal_records = assert_foreground_journals()
    # A declared script may launch a retained child. Its static ancestor is
    # durable before go, while all undeclared late-effect refusals above stay.
    declared = base / "declared-durable"
    declared.mkdir()
    (declared / "effigy.toml").write_text('''
[tasks.start]
run = [{task = "opaque"}]
[tasks.opaque]
durable = true
run = '"$EFFIGY_TEST_BIN" --run-id declared-child inner'
[tasks.inner]
run = 'touch completed'
''')
    run(declared, "start")
    assert (declared / "completed").exists()
    assert (declared / ".effigy/state/kernel.db").exists()
    assert not (home / ".effigy/state").exists()
    print(json.dumps({"schema": "q010.foreground-proof.v1", "short_runs": 24,
                      "checkouts": 3, "seconds": concurrent_seconds,
                      "database_files_created": len(projects), "retained_run_records": 0,
                      "foreground_terminal_records": foreground_terminal_records,
                      "sequence": "passed", "nested_hook_count": 1,
                      "builtin_suites": "passed", "suite_stop": "released", "suite_hook_count": 1,
                      "hook_loss": "stopped", "checkout_replacement": "survived", "nested_foreground_child": "ran", "declared_durable_descendant": "passed"}, sort_keys=True))
