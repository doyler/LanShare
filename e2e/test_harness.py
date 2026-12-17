"""Tests of the harness itself (no browser needed)."""

from __future__ import annotations

import os
import shlex
import signal
import subprocess
import tempfile
from pathlib import Path

from conftest import LanShare, _alive, _free_port, posix_only, sweep_orphaned_servers, wait_until

pytestmark = posix_only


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
            assert sweep_orphaned_servers() == 1
            assert not _alive(stale_pid), "an orphan of a test folder was left running"
            assert _alive(foreign_pid), "swept a server that isn't in a pytest-of-* folder"
            assert live.proc.poll() is None, "swept a server whose pytest is still running"
        finally:
            os.kill(foreign_pid, signal.SIGTERM)
            wait_until(lambda: not _alive(foreign_pid), message="the foreign server to stop")
