"""Harness for the LanShare browser end-to-end suite.

Every test gets its own server (the real release binary) on a free port with a
fresh, empty share directory. Server output goes to a log file, which is copied
next to the failure screenshot under ``e2e/test-results/`` when a test fails.

Environment:
  LANSHARE_BIN             use this binary instead of building target/release
  LANSHARE_E2E_PERF_SCALE  multiply the perf budgets (default 1.0)
  LANSHARE_E2E_BROWSER_PATH  launch this Chromium/Chrome executable instead of
                           Playwright's bundled one
"""

from __future__ import annotations

import json
import os
import re
import shutil
import socket
import subprocess
import sys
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


def pytest_configure(config: pytest.Config) -> None:
    # pytest-playwright resolves --output against the working directory; keep
    # artifacts in e2e/test-results wherever pytest is started from.
    if config.getoption("--output", default=None) == "test-results":
        config.option.output = str(E2E / "test-results")


@pytest.fixture(scope="session")
def browser_type_launch_args(browser_type_launch_args):
    # For machines where `playwright install` has no build (e.g. older macOS):
    # point at any recent Chromium/Chrome binary instead.
    exe = os.environ.get("LANSHARE_E2E_BROWSER_PATH")
    return {**browser_type_launch_args, "executable_path": exe} if exe else browser_type_launch_args


@pytest.fixture(scope="session")
def browser_context_args(browser_context_args):
    # Fixed locale: the UI formats counts with toLocaleString().
    return {**browser_context_args, "locale": "en-US"}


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


class LanShare:
    """One running `lanshare` process."""

    def __init__(self, binary: Path, root: Path, log_path: Path, flags: tuple[str, ...]):
        self.binary = binary
        self.root = root
        self.log_path = log_path
        self.flags = flags
        self.proc: subprocess.Popen | None = None
        self.url = ""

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
    """Factory: ``start_server(root, "--read-only", ...)`` → running LanShare."""
    servers: list[LanShare] = []

    def start(root: Path, *flags: str) -> LanShare:
        s = LanShare(lanshare_bin, root, tmp_path / f"server-{len(servers)}.log", flags)
        servers.append(s)
        s.start()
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

    def __init__(self) -> None:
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
def console_errors(request: pytest.FixtureRequest):
    guard = ConsoleErrors()
    if "context" in request.fixturenames or "page" in request.fixturenames:
        guard.attach(request.getfixturevalue("context"))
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


def throttle_upload(page: Page, bytes_per_sec: int | None):
    """Chromium only: limit (or, with None, unlimit) upload bandwidth."""
    cdp = page.context.new_cdp_session(page)
    cdp.send("Network.enable")
    cdp.send("Network.emulateNetworkConditions", {
        "offline": False, "latency": 0, "downloadThroughput": -1,
        "uploadThroughput": bytes_per_sec if bytes_per_sec else -1,
    })
    return cdp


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


chromium_only = pytest.mark.only_browser("chromium")
posix_only = pytest.mark.skipif(
    sys.platform == "win32" or os.geteuid() == 0,
    reason="needs POSIX permissions that apply to this user (not root)",
)
