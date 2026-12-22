"""Wait for a quiet machine (1-minute load average) before a measurement."""
import os
import sys
import time


def wait_idle(threshold, timeout=300.0, poll=2.0, log=None):
    """Block until os.getloadavg()[0] < threshold or timeout seconds passed.

    Returns {"waited_s", "load", "timed_out"}. threshold None/<=0 does nothing.
    The 1-minute average decays slowly, so a busy burst can cost a minute or two.
    """
    if not threshold or threshold <= 0:
        return {"waited_s": 0.0, "load": os.getloadavg()[0], "timed_out": False}
    t0 = time.monotonic()
    shown = False
    while True:
        load = os.getloadavg()[0]
        if load < threshold:
            return {"waited_s": time.monotonic() - t0, "load": load, "timed_out": False}
        if time.monotonic() - t0 >= timeout:
            return {"waited_s": time.monotonic() - t0, "load": load, "timed_out": True}
        if log and not shown:
            log("waiting for load average %.2f < %.2f ..." % (load, threshold))
            shown = True
        time.sleep(poll)
