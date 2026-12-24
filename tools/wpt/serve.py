#!/usr/bin/env python3
"""Starts `wpt serve` of a web-platform-tests checkout for `tools/lt wpt`; see README.md.

    VENV/bin/python -I tools/wpt/serve.py CHECKOUT SCRATCH

Everything listens on 127.0.0.1. Prints "PORTS {json}" when the servers answer and ends when standard
input is closed, so nothing is left over when the tool that started it is gone.
"""
import json
import multiprocessing.context
import os
import signal
import socket
import sys
import threading
import time
import urllib.request

HERE = os.path.dirname(os.path.abspath(__file__))
SCHEMES = {"http": 2, "http-local": 1, "http-public": 1, "https": 2, "https-local": 1, "https-public": 1, "h2": 1, "ws": 1, "wss": 1}


class Never:
    """Stands in for the event that asks a server to stop: nobody sets it, `end` kills the group.

    A real one is five named semaphores, and killing the group also kills the process that would unlink them. macOS
    has 10,000 of them and frees them only when it restarts; without one, no program can make a semaphore.
    """
    def set(self):
        end()

    def is_set(self):
        return False

    def wait(self, timeout=None):
        while timeout is None:
            time.sleep(3600)
        time.sleep(timeout)
        return False


def free_ports(n):
    socks = [socket.socket() for _ in range(n)]
    for s in socks:
        s.bind(("127.0.0.1", 0))
    ports = [s.getsockname()[1] for s in socks]
    for s in socks:
        s.close()
    return ports


def hold(server):
    """Takes connections and never answers; see testharnessreport.js."""
    def wait(c):
        with c:
            try:
                while c.recv(4096):
                    pass
            except OSError:
                pass
    while True:
        threading.Thread(target=wait, args=(server.accept()[0],), daemon=True).start()


def end(*_):
    os.killpg(os.getpgrp(), signal.SIGKILL)


def watch_parent():
    while os.read(0, 4096):
        pass
    end()


def announce(ports):
    """Waits for the first server, then tells the ports."""
    for _ in range(600):
        try:
            with urllib.request.urlopen("http://127.0.0.1:%d/resources/testharnessreport.js" % ports["http"][0], timeout=5) as r:
                if b"@wpt" in r.read():
                    print("PORTS " + json.dumps(ports), flush=True)
                    return
        except OSError:
            pass
        time.sleep(0.1)
    print("the server did not answer", file=sys.stderr)
    end()


def main():
    checkout, scratch = (os.path.abspath(p) for p in sys.argv[1:3])
    if os.getpgrp() != os.getpid():
        os.setpgrp()
    ports = {}
    free = free_ports(sum(SCHEMES.values()))
    for scheme, n in SCHEMES.items():
        ports[scheme] = [free.pop() for _ in range(n)]
    silent = socket.create_server(("127.0.0.1", 0), backlog=64)
    threading.Thread(target=hold, args=(silent,), daemon=True).start()
    os.makedirs(scratch, exist_ok=True)
    with open(os.path.join(HERE, "testharnessreport.js")) as f:
        report = f.read().replace("@HOLD_PORT@", str(silent.getsockname()[1]))
    with open(os.path.join(scratch, "testharnessreport.js"), "w") as f:
        f.write(report)
    # the checkout's own testdriver-vendor.js is empty; this one has the input of `leanium --test-input`
    with open(os.path.join(HERE, "testdriver-vendor.js")) as f, open(os.path.join(scratch, "testdriver-vendor.js"), "w") as g:
        g.write(f.read())
    config = {
        # Leanium's --local-only knows these two names and no others.
        "browser_host": "localhost",
        "alternate_hosts": {"alt": "127.0.0.1"},
        "server_host": "127.0.0.1",
        "check_subdomains": False,
        "ports": ports,
        "aliases": [{"url-path": "/resources/testharnessreport.js", "local-dir": scratch},
                    {"url-path": "/resources/testdriver-vendor.js", "local-dir": scratch}],
        "logging": {"level": "error", "suppress_handler_traceback": True},
    }
    path = os.path.join(scratch, "serve-config.json")
    with open(path, "w") as f:
        json.dump(config, f, indent=1)
    signal.signal(signal.SIGTERM, end)
    signal.signal(signal.SIGINT, end)
    threading.Thread(target=watch_parent, daemon=True).start()
    threading.Thread(target=announce, args=(ports,), daemon=True).start()
    # `python wpt serve`, but with -I the checkout has to be put on the path here
    sys.path.append(checkout)
    os.chdir(checkout)
    multiprocessing.context.BaseContext.Event = lambda self: Never()
    from tools.wpt import wpt
    wpt.main("wpt", ["--venv", sys.prefix, "--skip-venv-setup", "serve", "--config", path])


if __name__ == "__main__":
    sys.dont_write_bytecode = True
    main()
