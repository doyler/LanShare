"""Tests of the harness itself (no browser needed)."""

from __future__ import annotations

import os
import shlex
import signal
import subprocess
import tempfile
from pathlib import Path

from conftest import (
    WEIRD, LanShare, _alive, _free_port, _orphaned_servers, _parse_orphans, posix_only,
    saved_names, sweep_orphaned_servers, wait_until)

pytestmark = posix_only

SERVER = "/w/target/release/lanshare --dir {dir} --port 4000 --bind 127.0.0.1 --no-qr"
TEST_DIR = "/tmp/pytest-of-runner/pytest-0/test_x0"


def ps_lines(*procs: tuple[int, int, str]) -> str:
    return "\n".join(f"{pid:>6} {ppid:>6} {cmd}" for pid, ppid, cmd in procs)


def test_orphans_are_servers_whose_parent_is_not_a_python_process():
    ps = ps_lines(
        (1, 0, "/usr/bin/python3 /entrypoint.py"),
        (800, 1, "/usr/lib/systemd/systemd --user"),
        (900, 1, "/usr/bin/python3 -m pytest e2e"),
        (901, 1, "/w/.venv/bin/python /w/.venv/bin/pytest e2e"),
        (10, 1, SERVER.format(dir=TEST_DIR + "a")),             # adopted by init
        (11, 800, SERVER.format(dir=TEST_DIR + "b")),           # adopted by a subreaper
        (12, 4242, SERVER.format(dir=TEST_DIR + "c")),          # parent is gone from ps
        (20, 900, SERVER.format(dir=TEST_DIR + "d")),           # run still going
        (21, 901, SERVER.format(dir=TEST_DIR + "e")),           # run still going (venv)
        (13, 1, SERVER.format(dir=TEST_DIR + "f")),             # adopted by init, itself Python (container)
        (30, 1, SERVER.format(dir="/home/me/share")),           # not under pytest-of-*
        (31, 800, SERVER.format(dir="/home/me/share")),
        (40, 1, "/w/target/release/lanshare --dir /tmp/pytest-of-x/y"),  # not started by the harness
    )
    assert _parse_orphans(ps) == [10, 11, 12, 13]


def describe_servers() -> str:
    """Every `lanshare` process in `ps`, each with its parent: what a failed sweep should show."""
    out = subprocess.run(["ps", "-axww", "-o", "pid=,ppid=,command="], capture_output=True,
                         text=True).stdout
    lines = {ln.split(None, 2)[0]: ln for ln in out.splitlines() if ln.strip()}
    shown = []
    for ln in lines.values():
        if "lanshare" in ln and "--dir" in ln:
            pid, ppid, _ = ln.split(None, 2)
            shown += [ln, "   parent: " + lines.get(ppid, f"{ppid} (not in ps)")]
    return f"COLUMNS={os.environ.get('COLUMNS')!r}\n" + "\n".join(shown)


def start_orphan(binary: Path, root: Path, log: Path) -> tuple[LanShare, int]:
    """A server whose parent has exited, like one left by a killed pytest run:
    the shell backgrounds it and quits, so init adopts it. Returns it and its pid."""
    server = LanShare(binary, root, log, ())
    port = _free_port()
    server.url = f"http://127.0.0.1:{port}/"
    cmd = shlex.join([str(binary), "--dir", str(root), "--port", str(port),
                      "--bind", "127.0.0.1", "--no-qr"])
    out = subprocess.run(["sh", "-c", f"{cmd} </dev/null >{shlex.quote(str(log))} 2>&1 & echo $!"],
                         check=True, capture_output=True, text=True).stdout
    pid = int(out)

    def listening() -> bool:
        try:
            server.info()
            return True
        except OSError:
            return False

    wait_until(listening, message="the orphan to listen")
    return server, pid


def test_orphans_are_found_whatever_the_terminal_width(lanshare_bin, tmp_path, monkeypatch):
    # ps cuts each command line at $COLUMNS, even into a pipe; the sweep needs the whole line.
    (tmp_path / "stale").mkdir()
    stale, pid = start_orphan(lanshare_bin, tmp_path / "stale", tmp_path / "stale.log")
    try:
        monkeypatch.setenv("COLUMNS", "60")
        assert pid in _orphaned_servers()
    finally:
        os.kill(pid, signal.SIGTERM)
        wait_until(lambda: not _alive(pid), message="the orphan to stop")


def test_sweep_stops_only_orphans_of_a_killed_run(lanshare_bin: Path, tmp_path: Path, start_server):
    # tmp_path is under pytest-of-<user>, like the share folder of every test.
    assert any(part.startswith("pytest-of-") for part in tmp_path.parts)
    (tmp_path / "stale").mkdir()
    (tmp_path / "live").mkdir()
    with tempfile.TemporaryDirectory(prefix="lanshare-not-a-test-") as outside:
        stale, stale_pid = start_orphan(lanshare_bin, tmp_path / "stale", tmp_path / "stale.log")
        live = start_server(tmp_path / "live")
        foreign, foreign_pid = start_orphan(lanshare_bin, Path(outside), tmp_path / "foreign.log")
        try:
            seen = describe_servers()
            assert sweep_orphaned_servers() == 1, seen
            assert not _alive(stale_pid), "an orphan of a test folder was left running"
            assert _alive(foreign_pid), "swept a server that isn't in a pytest-of-* folder"
            assert live.proc.poll() is None, "swept a server whose pytest is still running"
        finally:
            os.kill(foreign_pid, signal.SIGTERM)
            wait_until(lambda: not _alive(foreign_pid), message="the foreign server to stop")


def test_saved_names_are_exact_per_browser():
    # Observed on Playwright 1.66.0: Chromium and Firefox are the same everywhere; WebKit keeps
    # spaces in the Playwright noble image but replaces them on GitHub's ubuntu-latest (#198).
    assert saved_names(WEIRD, "chromium") == {"it's _weird_ #1 & 100%.txt"}
    assert saved_names(WEIRD, "firefox") == {"it's _weird_ #1 & 100_.txt"}
    assert saved_names(WEIRD, "webkit") == {"it's _weird_ #1 & 100%.txt",
                                            "it's__weird__#1_&_100%.txt"}
