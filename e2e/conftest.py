"""Harness for the LanShare browser end-to-end suite.

Every test gets its own server (the real release binary) on a free port with a
fresh, empty share directory. Server output goes to a log file, which is copied
next to the failure screenshot under ``e2e/test-results/`` when a test fails.

Environment:
  LANSHARE_BIN             use this binary instead of building target/release
  LANSHARE_E2E_PERF_SCALE  multiply the perf budgets (default 1.0)
  LANSHARE_E2E_BROWSER_PATH  launch this Chromium/Chrome executable instead of
                           Playwright's bundled one (Chromium runs only)

Browsers: Chromium by default; pick others with ``--browser firefox`` or
``--browser webkit`` (repeatable). Browser differences live here, not in tests:
``only_in()`` for tests a browser can't run, ``allow_http_error()`` for console
output, ``make_phone`` for the phone context.

A killed run (``kill -9``) can't stop its servers. The next session sweeps them:
see ``sweep_orphaned_servers``.
"""

from __future__ import annotations

import json
import os
import re
import shutil
import signal
import socket
import subprocess
import sys
import threading
import time
import urllib.request
from urllib.parse import urlsplit
from pathlib import Path

import pytest
from playwright.sync_api import BrowserContext, Page, expect

E2E = Path(__file__).resolve().parent
REPO = E2E.parent
EXE = "lanshare.exe" if sys.platform == "win32" else "lanshare"

WEIRD = "it's \"weird\" #1 & 100%.txt"
JAPANESE = "日本語 ✓.pdf"
TREE_FILES = 1201
TREE_SUBDIRS = 24
MIB = 1024 * 1024

PERF_SCALE = float(os.environ.get("LANSHARE_E2E_PERF_SCALE", "1"))

expect.set_options(timeout=10_000)

# Installed in every page before the app runs: report CSP violations as console
# errors (so the console guard catches them in every browser) and record every
# toast, because toasts vanish after a few seconds and at most four are shown.
INIT_SCRIPT = r"""
(() => {
  document.addEventListener('securitypolicyviolation', (e) => {
    console.error(`CSP violation: ${e.violatedDirective} blocked ${e.blockedURI || 'inline'}`
      + ` at ${e.sourceFile || '?'}:${e.lineNumber || '?'}`);
  });
  window.__toasts = [];
  const watch = () => {
    const box = document.getElementById('toasts');
    if (!box) return;
    new MutationObserver((muts) => {
      for (const m of muts) {
        for (const n of m.addedNodes) {
          if (!(n instanceof Element) || !n.classList.contains('toast')) continue;
          const type = [...n.classList].find((c) => c !== 'toast') || '';
          const msg = n.querySelector('.msg');
          window.__toasts.push({ type, text: msg ? msg.textContent : n.textContent });
        }
      }
    }).observe(box, { childList: true });
  };
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', watch);
  else watch();
})();
"""


# --------------------------------------------------------------------- pytest


def pytest_sessionstart(session: pytest.Session) -> None:
    session.config.stash[_SWEPT] = sweep_orphaned_servers()


def pytest_terminal_summary(terminalreporter, config: pytest.Config) -> None:
    if n := config.stash.get(_SWEPT, 0):
        terminalreporter.write_line(
            f"swept {n} orphaned lanshare server(s) left by an earlier killed run")


def pytest_configure(config: pytest.Config) -> None:
    # pytest-playwright resolves --output against the working directory; keep
    # artifacts in e2e/test-results wherever pytest is started from.
    if config.getoption("--output", default=None) == "test-results":
        config.option.output = str(E2E / "test-results")


@pytest.fixture(scope="session")
def browser_type_launch_args(browser_type_launch_args, browser_name):
    # For machines where `playwright install` has no build (e.g. older macOS):
    # point at any recent Chromium/Chrome binary instead.
    exe = os.environ.get("LANSHARE_E2E_BROWSER_PATH")
    if exe and browser_name == "chromium":
        return {**browser_type_launch_args, "executable_path": exe}
    return browser_type_launch_args


@pytest.fixture(scope="session")
def browser_context_args(browser_context_args):
    # Fixed locale: the UI formats counts with toLocaleString().
    return {**browser_context_args, "locale": "en-US"}


def only_in(*browsers: str, reason: str):
    """Run a test only in ``browsers``; elsewhere it is skipped with ``reason``."""
    return pytest.mark.browsers(*browsers, reason=reason)


CDP_DRAG = "drops real folders with CDP Input.dispatchDragEvent, which only Chromium has"
# Playwright's WebKit leaves hidden entries out of set_input_files() on a folder.
NEEDS_HIDDEN_IN_PICK = only_in(
    "chromium", "firefox", reason="needs .git/.venv in a folder pick; WebKit leaves hidden entries out")


def pytest_runtest_setup(item: pytest.Item) -> None:
    # pytest-playwright's only_browser/skip_browser skip without saying why.
    browser = getattr(item, "callspec", None) and item.callspec.params.get("browser_name")
    if not browser:
        return
    mark = item.get_closest_marker("browsers")
    if mark and browser not in mark.args:
        pytest.skip(f"{mark.kwargs['reason']} (runs in {', '.join(mark.args)})")
    if item.get_closest_marker("perf") and browser != "chromium":
        pytest.skip("perf budgets are calibrated on Chromium; other browsers are out of scope (#44)")


@pytest.hookimpl(wrapper=True, tryfirst=True)
def pytest_runtest_makereport(item: pytest.Item, call: pytest.CallInfo):
    rep = yield
    setattr(item, f"rep_{rep.when}", rep)
    return rep


def _failed(request: pytest.FixtureRequest) -> bool:
    rep = getattr(request.node, "rep_call", None)
    return rep is None or rep.failed


def _completed(request: pytest.FixtureRequest) -> bool:
    """The test body ran to the end (an xfail that failed as expected did not)."""
    rep = getattr(request.node, "rep_call", None)
    return rep is not None and rep.passed


# --------------------------------------------------------------------- server


def _free_port() -> int:
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


# No proxies: a proxy from the environment must not see loopback requests.
_opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))


class UploadThrottle:
    """A TCP forwarder in front of a server that can limit upload bandwidth.

    Works the same in every browser (CDP network emulation is Chromium only).
    Bytes from the browser are paced per connection, so a page load in another
    tab is not queued behind an upload; bytes to the browser pass unthrottled.
    It forwards raw TCP, so the server sees real, partial request bodies, and a
    cancelled upload truncates the body upstream as it would without the proxy.
    """

    CHUNK = 16 * 1024

    def __init__(self, target_port: int) -> None:
        self._target = ("127.0.0.1", target_port)
        self._rate: int | None = None
        self._lock = threading.Lock()
        self._socks: list[socket.socket] = []
        self._listener = socket.socket()
        # A small receive buffer, set before listen() so that accepted sockets
        # inherit it: the browser can't run far ahead of the throttle, and its
        # upload progress stays close to what the server has received.
        self._listener.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 64 * 1024)
        self._listener.bind(("127.0.0.1", 0))
        self._listener.listen(64)
        self.port = self._listener.getsockname()[1]
        threading.Thread(target=self._accept, daemon=True).start()

    def limit(self, bytes_per_sec: int | None) -> None:
        """Limit each connection's upload to ``bytes_per_sec`` (None: no limit)."""
        self._rate = bytes_per_sec

    def _accept(self) -> None:
        while True:
            try:
                down, _ = self._listener.accept()
            except OSError:
                return  # stopped
            try:
                up = socket.create_connection(self._target)
            except OSError:
                _close(down)  # the server is gone: the browser sees a reset
                continue
            with self._lock:
                self._socks += [down, up]
            open_pumps = [2]
            for src, dst, throttled in ((down, up, True), (up, down, False)):
                threading.Thread(target=self._pump, daemon=True,
                                 args=(src, dst, throttled, (down, up), open_pumps)).start()

    def _pump(self, src, dst, throttled: bool, pair, open_pumps: list[int]) -> None:
        due = time.monotonic()
        try:
            while data := src.recv(self.CHUNK):
                rate = self._rate if throttled else None
                if rate:
                    due = max(due, time.monotonic()) + len(data) / rate
                    time.sleep(max(0.0, due - time.monotonic()))
                dst.sendall(data)
            dst.shutdown(socket.SHUT_WR)  # pass the end of the stream on
        except OSError:
            for sock in pair:  # a reset on either side ends both directions
                _close(sock)
        with self._lock:
            open_pumps[0] -= 1
            last = open_pumps[0] == 0
        if last:
            for sock in pair:
                _close(sock)

    def stop(self) -> None:
        _close(self._listener)
        with self._lock:
            for sock in self._socks:
                _close(sock)


def _close(sock: socket.socket) -> None:
    """Close ``sock``, waking any thread blocked on it (close() alone doesn't on Linux)."""
    try:
        sock.shutdown(socket.SHUT_RDWR)
    except OSError:
        pass
    sock.close()


_SWEPT = pytest.StashKey[int]()

# What `LanShare.start` runs; the directory is the share under pytest's temp root.
_SERVER_CMD = re.compile(
    r"^(?P<exe>.*?lanshare(?:\.exe)?) --dir (?P<dir>.+?) --port \d+ --bind 127\.0\.0\.1 --no-qr")
_PS_LINE = re.compile(r"^\s*(?P<pid>\d+)\s+(?P<ppid>\d+)\s+(?P<cmd>.*)$")


def _orphaned_servers() -> list[int]:
    """Pids of `lanshare` servers that an earlier, killed pytest run left behind.

    A server counts only if it was started the way `LanShare.start` does it, its
    share is under a ``pytest-of-*`` temp folder, and its parent is no longer a
    Python process. A killed run's servers are adopted by pid 1 or, on a machine
    with a subreaper (a hosted CI runner, ``systemd --user``), by that instead, so
    "ppid is 1" isn't the test. A server the user started, or one of a run still
    going (its parent is that run's Python), never matches."""
    if sys.platform == "win32":
        return []
    try:
        # -ww: Linux ps cuts each line at $COLUMNS even into a pipe, and a cut line loses --no-qr.
        out = subprocess.run(["ps", "-axww", "-o", "pid=,ppid=,command="], capture_output=True,
                             text=True, timeout=10, check=True).stdout
    except (OSError, subprocess.SubprocessError):
        return []
    return _parse_orphans(out)


def _parse_orphans(out: str) -> list[int]:
    """The pids `_orphaned_servers` would stop, from `ps -axo pid=,ppid=,command=` output."""
    procs = {}
    for line in out.splitlines():
        if ps := _PS_LINE.match(line):
            procs[ps["pid"]] = ps
    pids = []
    for ps in procs.values():
        cmd = _SERVER_CMD.match(ps["cmd"])
        if cmd and any(part.startswith("pytest-of-") for part in Path(cmd["dir"]).parts) \
                and (ps["ppid"] == "1" or not _is_python(procs.get(ps["ppid"]))):
            pids.append(int(ps["pid"]))
    return pids


def _is_python(ps: re.Match | None) -> bool:
    """Whether the `ps` line is a Python process (the pytest run that owns a server)."""
    argv0 = ps["cmd"].split(None, 1)[0] if ps else ""
    return Path(argv0).name.lower().startswith("python")


def sweep_orphaned_servers() -> int:
    """Stop the servers `_orphaned_servers` finds. Returns how many were stopped.

    Nothing ties a server to its pytest process, and there is no parent-death
    signal on macOS, so a killed run leaves them (and their ports and share
    folders) behind. Quietly does nothing on Windows."""
    pids = _orphaned_servers()
    for pid in pids:
        try:
            os.kill(pid, signal.SIGTERM)
        except OSError:
            pass
    deadline = time.monotonic() + 5
    for pid in pids:
        while time.monotonic() < deadline and _alive(pid):
            time.sleep(0.05)
        if _alive(pid):
            try:
                os.kill(pid, signal.SIGKILL)
            except OSError:
                pass
    return len(pids)


def _alive(pid: int) -> bool:
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    except OSError:
        return True  # exists, but isn't ours to signal
    return True


class LanShare:
    """One running `lanshare` process (behind an `UploadThrottle` if asked for)."""

    def __init__(self, binary: Path, root: Path, log_path: Path, flags: tuple[str, ...]):
        self.binary = binary
        self.root = root
        self.log_path = log_path
        self.flags = flags
        self.proc: subprocess.Popen | None = None
        self.url = ""
        self.throttle: UploadThrottle | None = None

    def start(self) -> None:
        for _ in range(3):
            port = _free_port()
            self.url = f"http://127.0.0.1:{port}/"
            with open(self.log_path, "ab") as log:
                self.proc = subprocess.Popen(
                    [str(self.binary), "--dir", str(self.root), "--port", str(port),
                     "--bind", "127.0.0.1", "--no-qr", *self.flags],
                    stdin=subprocess.DEVNULL, stdout=log, stderr=subprocess.STDOUT,
                )
            deadline = time.monotonic() + 10
            while time.monotonic() < deadline and self.proc.poll() is None:
                try:
                    with _opener.open(self.url + "api/info", timeout=1):
                        return
                except OSError:
                    time.sleep(0.05)
            self._terminate()
            if "already in use" in self.log():
                continue  # lost the port race: try another one
            raise RuntimeError(f"lanshare did not start ({self.url}):\n{self.log()}")
        raise RuntimeError(f"lanshare could not find a free port:\n{self.log()}")

    def add_throttle(self) -> None:
        """Route ``url`` through an `UploadThrottle` (unlimited until ``limit_upload``)."""
        self.throttle = UploadThrottle(urlsplit(self.url).port)
        self.url = f"http://127.0.0.1:{self.throttle.port}/"

    def limit_upload(self, bytes_per_sec: int | None) -> None:
        """Limit (or, with None, unlimit) upload bandwidth to this server."""
        assert self.throttle, "start the server with start_server(..., throttle=True)"
        self.throttle.limit(bytes_per_sec)

    def info(self) -> dict:
        with _opener.open(self.url + "api/info", timeout=5) as r:
            return json.load(r)

    def log(self) -> str:
        try:
            return self.log_path.read_text(errors="replace")
        except FileNotFoundError:
            return ""

    def _terminate(self) -> None:
        if self.proc is None or self.proc.poll() is not None:
            return
        self.proc.terminate()
        try:
            self.proc.wait(5)
        except subprocess.TimeoutExpired:
            self.proc.kill()
            self.proc.wait()

    def stop(self) -> int | None:
        """Stop the server. Returns its exit code if it had already exited."""
        code = self.proc.poll() if self.proc else None
        if self.throttle:
            self.throttle.stop()
        self._terminate()
        return code


@pytest.fixture(scope="session")
def lanshare_bin() -> Path:
    env = os.environ.get("LANSHARE_BIN")
    if env:
        p = Path(env)
        assert p.is_file(), f"LANSHARE_BIN={env} does not exist"
        return p
    # A no-op when up to date, so a stale binary is never tested.
    subprocess.run(["cargo", "build", "--release", "--locked", "--quiet"], cwd=REPO, check=True)
    return REPO / "target" / "release" / EXE


@pytest.fixture
def share(tmp_path: Path) -> Path:
    d = tmp_path / "share"
    d.mkdir()
    return d


@pytest.fixture
def start_server(lanshare_bin: Path, tmp_path: Path, request: pytest.FixtureRequest, output_path: str):
    """Factory: ``start_server(root, "--read-only", ...)`` → running LanShare.

    With ``throttle=True`` the browser reaches it through an `UploadThrottle`,
    and ``server.limit_upload(bytes_per_sec)`` keeps uploads in flight."""
    servers: list[LanShare] = []

    def start(root: Path, *flags: str, throttle: bool = False) -> LanShare:
        s = LanShare(lanshare_bin, root, tmp_path / f"server-{len(servers)}.log", flags)
        servers.append(s)
        s.start()
        if throttle:
            s.add_throttle()
        return s

    yield start

    crashed = [(s, code) for s in servers if (code := s.stop()) is not None]
    if _failed(request) or crashed:
        out = Path(output_path)
        out.mkdir(parents=True, exist_ok=True)
        for s in servers:
            if s.log_path.exists():
                shutil.copy(s.log_path, out / s.log_path.name)
    if crashed:
        s, code = crashed[0]
        pytest.fail(f"lanshare exited during the test (code {code}):\n{s.log()}")


@pytest.fixture
def server(start_server, share: Path) -> LanShare:
    return start_server(share)


# --------------------------------------------------------------- console guard


class ConsoleErrors:
    """Collects console errors, uncaught exceptions and CSP violations."""

    def __init__(self, browser_name: str) -> None:
        self.browser_name = browser_name
        self.errors: list[str] = []
        self._allowed: list[tuple[re.Pattern, int | None]] = []

    def attach(self, ctx: BrowserContext) -> BrowserContext:
        ctx.add_init_script(INIT_SCRIPT)
        ctx.on("console", self._on_console)
        ctx.on("weberror", lambda e: self.errors.append(f"uncaught: {e.error}"))
        return ctx

    def _on_console(self, msg) -> None:
        if msg.type != "error":
            return
        # Previews are served with `CSP: sandbox`, so Chrome logs that it blocked
        # Playwright's injected script and the favicon there. That is the
        # hardening working, not an app error.
        if msg.page and urlsplit(msg.page.url).path == "/api/download":
            return
        self.errors.append(msg.text)

    def allow(self, pattern: str, count: int | None = None) -> None:
        """Expect errors matching ``pattern`` (exactly ``count`` of them, if given)."""
        self._allowed.append((re.compile(pattern), count))

    def allow_in(self, browser: str, pattern: str, count: int | None = None) -> None:
        """Like ``allow``, but only in ``browser`` (a quirk of that browser)."""
        if self.browser_name == browser:
            self.allow(pattern, count)

    def allow_http_error(self, status: int, count: int | None = None) -> None:
        """Expect failed requests with this HTTP status (exactly ``count``, if given).

        Chromium and WebKit log each one ("… responded with a status of 403");
        Firefox logs none, so there any such error is unexpected."""
        if self.browser_name != "firefox":
            self.allow(rf"status of {status}\b", count)

    def problems(self) -> list[str]:
        out = []
        unexpected = [e for e in self.errors if not any(p.search(e) for p, _ in self._allowed)]
        if unexpected:
            out.append(f"unexpected console errors: {unexpected}")
        for p, count in self._allowed:
            n = sum(1 for e in self.errors if p.search(e))
            if count is not None and n != count:
                out.append(f"expected {count} console error(s) matching {p.pattern!r}, got {n}: {self.errors}")
        return out


@pytest.fixture(autouse=True)
def console_errors(request: pytest.FixtureRequest, browser_name: str):
    guard = ConsoleErrors(browser_name)
    if "context" in request.fixturenames or "page" in request.fixturenames:
        guard.attach(request.getfixturevalue("context"))
    elif "new_context" in request.fixturenames:
        # Set it up first so that it is torn down after the check: closing a
        # context screenshots its pages, and in WebKit the <style> Playwright
        # injects to hide the caret is a CSP violation, not an app error.
        request.getfixturevalue("new_context")
    yield guard
    problems = guard.problems()
    if problems and _completed(request):
        pytest.fail("\n".join(problems))
    elif problems:
        print("\n".join(problems))


@pytest.fixture
def make_context(new_context, console_errors: ConsoleErrors):
    """Another browser context (dark mode, a phone, a second client), guarded too."""

    def make(**kwargs) -> BrowserContext:
        return console_errors.attach(new_context(**kwargs))

    return make


@pytest.fixture
def make_phone(make_context, browser_name: str):
    """A new page in a phone-sized touch context (390×844, like an iPhone)."""

    def make() -> Page:
        phone = {"viewport": {"width": 390, "height": 844}, "has_touch": True, "device_scale_factor": 2}
        if browser_name != "firefox":  # Playwright's Firefox has no is_mobile
            phone["is_mobile"] = True
        return make_context(**phone).new_page()

    return make


# ---------------------------------------------------------------- test data


def make_tree(dest: Path) -> Path:
    """1,201 files in 24 subfolders: 12 × subNN/deeper/ × 100, plus one at the top."""
    for i in range(12):
        sub = dest / f"sub{i:02d}" / "deeper"
        sub.mkdir(parents=True)
        for j in range(100):
            (sub / f"f{j:03d}.txt").write_text(f"{i}-{j}")
    (dest / "root file.md").write_text("# hi")
    return dest


def make_project(dest: Path, dist: bool = False) -> Path:
    """A project folder: 3 files worth keeping, and 4 ignored folders holding 5 files.

    The ignored folders are ``.git``, ``.venv``, ``pkg/__pycache__`` and ``node_modules``,
    which has a ``node_modules`` of its own inside. With ``dist=True`` there is also a
    ``dist`` folder (one more file), which only a ``--ignore dist`` server skips.
    """
    files = {
        "README.md": "# project",
        "src/a.txt": "a",
        "pkg/m.py": "print()",
        "pkg/__pycache__/m.pyc": "pyc",
        "node_modules/x/index.js": "x",
        "node_modules/x/node_modules/y/index.js": "y",
        ".venv/pyvenv.cfg": "home = /usr/bin",
        ".git/HEAD": "ref: refs/heads/main",
    }
    if dist:
        files["dist/bundle.js"] = "bundle"
    for rel, text in files.items():
        f = dest / rel
        f.parent.mkdir(parents=True, exist_ok=True)
        f.write_text(text)
    return dest


@pytest.fixture(scope="session")
def src(tmp_path_factory: pytest.TempPathFactory) -> Path:
    """Source files the browser uploads (built once per session)."""
    d = tmp_path_factory.mktemp("src")
    (d / WEIRD).write_text("weird content")
    (d / JAPANESE).write_bytes(b"%PDF-1.4 fake")
    (d / "plain.txt").write_text("plain")
    make_tree(d / "tree")
    with open(d / "big.bin", "wb") as f:
        f.truncate(32 * MIB)
    with open(d / "two-mib.bin", "wb") as f:
        f.truncate(2 * MIB)
    return d


# ------------------------------------------------------------------ helpers


def files_under(root: Path) -> list[str]:
    """Every file below ``root`` (hidden ones included), as sorted relative paths."""
    return sorted(p.relative_to(root).as_posix() for p in root.rglob("*") if p.is_file())


def wait_until(fn, timeout: float = 10, message: str = "condition", page: Page | None = None) -> None:
    """Poll ``fn``. Pass ``page`` when ``fn`` depends on Playwright callbacks
    (routes, events): the sync API only dispatches them inside its own calls."""
    deadline = time.monotonic() + timeout
    while not fn():
        if time.monotonic() > deadline:
            raise AssertionError(f"timed out after {timeout}s waiting for {message}")
        if page is not None:
            page.wait_for_timeout(50)
        else:
            time.sleep(0.05)


def wait_js(page: Page, expression: str, timeout: float = 120, message: str = "") -> None:
    """Poll a JS expression with page.evaluate().

    Use this instead of expect()/wait_for_selector() while the app builds
    thousands of rows: Playwright's in-page waiters slow that down many-fold."""
    deadline = time.monotonic() + timeout
    while not page.evaluate(expression):
        if time.monotonic() > deadline:
            raise AssertionError(f"timed out after {timeout}s waiting for {message or expression}")
        time.sleep(0.5)


def toasts(page: Page) -> list[dict]:
    """Every toast shown on ``page`` so far, oldest first: ``{type, text}``."""
    return page.evaluate("window.__toasts")


def wait_toast(page: Page, pattern: str, timeout: float = 15_000) -> dict:
    """Wait for a toast whose text matches ``pattern`` (regex) and return it."""
    page.wait_for_function(
        "re => window.__toasts.some((t) => new RegExp(re).test(t.text))",
        arg=pattern, timeout=timeout,
    )
    return next(t for t in toasts(page) if re.search(pattern, t["text"]))


# What each browser does to the name of a saved download, as (always, sometimes):
# characters it always replaces with "_", and characters it replaces on some platforms only.
# Observed with Playwright 1.66.0 and the server's Content-Disposition (a filename= fallback
# plus filename*=UTF-8''...): Chromium and Firefox behave the same everywhere. WebKit keeps
# spaces in the Playwright noble image (WebKit 27.2) but replaces them on GitHub's
# ubuntu-latest runner (#198). Its sanitising depends on the system libraries, not just the OS.
_SAVED_NAME_REPLACES = {
    "chromium": ('"', ""),
    "webkit": ('"', " "),
    "firefox": ('"%', ""),
}


def saved_names(name: str, browser_name: str) -> set[str]:
    """Every file name ``browser_name`` may suggest for a download named ``name``.

    Exact, not loose: the characters in "sometimes" are all replaced or all kept, and
    nothing else may change."""
    always, sometimes = _SAVED_NAME_REPLACES[browser_name]
    return {
        "".join("_" if c in always or (c in replaced) else c for c in name)
        for replaced in ({""} if not sometimes else {"", sometimes})
    }


def css_str(value: str) -> str:
    """Quote ``value`` for a CSS attribute selector."""
    return '"' + value.replace("\\", "\\\\").replace('"', '\\"') + '"'


def row(page: Page, name: str):
    return page.locator(f"#rows tr[data-name={css_str(name)}]")


def row_action(page: Page, name: str, title: str):
    """Hover a row and return one of its action buttons (Download/Rename/Delete)."""
    r = row(page, name)
    r.hover()
    return r.locator(f"button[title={css_str(title)}]")


def open_app(page: Page, server: LanShare, hash_path: str = "", timeout: float = 10_000) -> None:
    """Load the UI and wait until the listing is shown, live updates are on and
    /api/info has been read (the footer shows the version; folder drops need its
    ignore list)."""
    page.goto(server.url + (f"#/{hash_path}" if hash_path else ""))
    expect(page.locator("#live.on")).to_be_visible(timeout=timeout)
    expect(page.locator("#footer-version")).not_to_be_empty(timeout=timeout)


def set_visibility(page: Page, state: str) -> None:
    """Pretend ``page`` is a hidden (or visible) tab. Headless Chromium reports
    every tab as visible, so override the Page Visibility API and fire the event."""
    page.evaluate(
        """(state) => {
          Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => state });
          Object.defineProperty(document, 'hidden', { configurable: true, get: () => state === 'hidden' });
          document.dispatchEvent(new Event('visibilitychange'));
        }""",
        state,
    )


posix_only = pytest.mark.skipif(
    sys.platform == "win32" or os.geteuid() == 0,
    reason="needs POSIX permissions that apply to this user (not root)",
)
