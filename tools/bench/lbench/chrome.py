"""Launching Chrome for `bench.py js`."""
import atexit
import json
import os
import shutil
import signal
import subprocess
import tempfile
import time
import urllib.request

from .ws import Cdp

ENV_CHROME = "LEANIUM_BENCH_CHROME"
ENV_LEANIUM = "LEANIUM_BENCH_LEANIUM"

BASE_FLAGS = [
    "--headless=new", "--no-first-run", "--no-default-browser-check",
    "--password-store=basic", "--use-mock-keychain",
    "--disable-background-networking", "--disable-component-update",
    "--disable-sync", "--disable-breakpad", "--disable-crash-reporter",
    "--force-device-scale-factor=1", "--window-size=1280,720",
]
HERMETIC = "--host-resolver-rules=MAP * ~NOTFOUND , EXCLUDE 127.0.0.1 , EXCLUDE localhost"

_live = set()  # (pgid, profile dir) of sessions that must be cleaned up


def resolve_chrome(arg):
    path = arg or os.environ.get(ENV_CHROME)
    if not path:
        raise SystemExit("Chrome path not set: pass --chrome PATH or set %s" % ENV_CHROME)
    if not os.access(path, os.X_OK):
        raise SystemExit("Chrome not executable: %s" % path)
    return path


def resolve_leanium(arg):
    path = arg or os.environ.get(ENV_LEANIUM)
    if not path or not os.access(path, os.X_OK):
        raise SystemExit("leanium binary not found: pass --leanium PATH or set %s" % ENV_LEANIUM)
    return path


def kill_group(pgid, proc=None):
    for sig in (signal.SIGTERM, signal.SIGKILL):
        try:
            os.killpg(pgid, sig)
        except (ProcessLookupError, PermissionError):
            return
        t = time.time()
        while time.time() - t < 3:
            try:
                os.killpg(pgid, 0)
            except (ProcessLookupError, PermissionError):  # EPERM: only zombies left
                if proc is not None:
                    try:
                        proc.wait(timeout=1)
                    except Exception:
                        pass
                return
            time.sleep(0.05)


def _cleanup_all():
    for pgid, prof in list(_live):
        kill_group(pgid)
        shutil.rmtree(prof, ignore_errors=True)
        _live.discard((pgid, prof))


atexit.register(_cleanup_all)


class ChromeSession:
    """One Chrome instance with a throw-away profile and a DevTools connection."""

    def __init__(self, chrome, hermetic=True, js=True, extra=()):
        self.chrome, self.hermetic, self.js, self.extra = chrome, hermetic, js, list(extra)
        self.prof = None
        self.proc = None
        self.cdp = None
        self.token = None
        self.launch_ready_ms = None

    def __enter__(self):
        self.prof = tempfile.mkdtemp(prefix="lbench-prof-")
        self.token = os.path.basename(self.prof)
        args = [self.chrome] + BASE_FLAGS + ["--user-data-dir=" + self.prof,
                                             "--remote-debugging-port=0"]
        if self.hermetic:
            args.append(HERMETIC)
        args += self.extra + ["about:blank"]
        t0 = time.perf_counter()
        self.proc = subprocess.Popen(args, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                                     stderr=subprocess.DEVNULL, start_new_session=True)
        self.pgid = self.proc.pid
        _live.add((self.pgid, self.prof))
        port_file = os.path.join(self.prof, "DevToolsActivePort")
        deadline = time.time() + 60
        port = None
        while time.time() < deadline:
            if self.proc.poll() is not None:
                raise RuntimeError("Chrome exited early (code %s)" % self.proc.returncode)
            try:
                with open(port_file) as f:
                    txt = f.read().split("\n")
                if len(txt) >= 2 and txt[0].isdigit():
                    port = int(txt[0])
                    break
            except OSError:
                pass
            time.sleep(0.005)
        if port is None:
            raise RuntimeError("DevToolsActivePort did not appear")
        target = None
        while time.time() < deadline:
            try:
                with urllib.request.urlopen("http://127.0.0.1:%d/json/list" % port, timeout=5) as r:
                    lst = json.load(r)
                pages = [t for t in lst if t.get("type") == "page"]
                if pages:
                    target = pages[0]
                    break
            except Exception:
                pass
            time.sleep(0.005)
        if target is None:
            raise RuntimeError("no page target")
        self.cdp = Cdp(target["webSocketDebuggerUrl"])
        self.cdp.call("Page.enable")
        self.launch_ready_ms = (time.perf_counter() - t0) * 1000.0
        return self

    def __exit__(self, *exc):
        try:
            if self.cdp:
                self.cdp.close()
        finally:
            if self.proc is not None:
                kill_group(self.pgid, self.proc)
            if self.prof:
                shutil.rmtree(self.prof, ignore_errors=True)
                _live.discard((self.pgid, self.prof))
        return False
