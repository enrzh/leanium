"""Exercise the regular browser through its isolated local channel."""
import json
import os
import random
import select
import subprocess
import sys
import tempfile
import time


def exercise(process):
    def ask(op, **args):
        data = json.dumps(dict(op=op, **args)) + "\n"
        process.stdin.write(data)
        process.stdin.flush()
        if not select.select([process.stdout], [], [], 10)[0]:
            raise TimeoutError(op)
        line = process.stdout.readline()
        assert line, ("unexpected EOF", op, process.poll())
        assert "Blue Fox" not in line and "value" not in line
        return json.loads(line)

    def snapshot(ready=lambda s: True):
        limit = time.monotonic() + 6
        while True:
            s = ask("snapshot")
            if s["ok"] and ready(s):
                return s
            assert s["ok"] or s.get("error") == "wait", s
            assert time.monotonic() < limit, s
            time.sleep(.04)

    def one(s, key):
        node, = [c for c in s["controls"] if c["key"] == key]
        return node

    def send(op, **args):
        assert ask(op, **args)["ok"], op

    def reject(op, why=("invalid", "refused"), **args):
        answer = ask(op, **args)
        assert set(answer) == {"ok", "error"} and answer["ok"] is False and answer["error"] in why, (op, answer)

    def layout(s):
        return [c["key"] for c in s["controls"]]

    told = ask("help")
    assert told["ok"] and "snapshot" in told["ops"] and told["tabs"] == 6 and "mark" in told["keys"]
    # It waits for the page instead of sending the client round.
    first_look = ask("snapshot")
    assert first_look["ok"], first_look
    initial = snapshot()
    reject("close")
    reject("switch", tab=999)
    reject("navigate", keys=["file:"])
    reject("open", keys=["mark", "mark"])
    reject("snapshot", extra=True)
    reject("eval")
    reject("navigate", url="about:blank")
    old = one(initial, "mark")["ref"]
    keys = ["animal", "colour", "flag", "mark", "contact", "protected", "locked", "button"]
    random.shuffle(keys)
    send("navigate", keys=keys)
    reject("press", target=old)
    s = snapshot(lambda s: layout(s) == keys)
    assert all(not c["blocked"] for c in s["controls"] if c["key"] in {"animal", "colour", "flag", "mark", "button"})
    for key in ["protected", "contact", "locked"]:
        node = one(s, key)
        assert node["blocked"]
        for op in ["focus", "press", "fill"]:
            reject(op, target=node["ref"], **({"text": "Blue Fox"} if op == "fill" else {}))
    for text in ["", " ", "x" * 33, "a1", "<b>", "a@b", "two\nlines"]:
        reject("fill", target=one(snapshot(), "animal")["ref"], text=text)
    assert not one(snapshot(), "animal")["filled"]
    send("focus", target=one(snapshot(), "animal")["ref"])
    s = snapshot(lambda s: one(s, "animal")["focused"])
    send("fill", target=one(s, "animal")["ref"], text="Blue Fox")
    s = snapshot(lambda s: one(s, "animal")["filled"])
    assert not one(s, "colour")["filled"]
    old = one(s, "flag")["ref"]
    send("press", target=old)
    reject("press", target=old)
    s = snapshot(lambda s: one(s, "flag")["checked"])
    assert not one(s, "mark")["checked"]
    send("scroll", y=320)
    s = snapshot(lambda s: s["y"] > 0)
    first = s["tab"]
    second_keys = list(reversed(keys))
    send("open", keys=second_keys)
    second = snapshot(lambda s: layout(s) == second_keys)
    assert second["tabs"] == 2 and second["tab"] != first
    stale = one(second, "flag")["ref"]
    send("switch", tab=first)
    send("switch", tab=second["tab"])
    reject("press", target=stale)
    assert not one(snapshot(), "flag")["checked"]
    next_field = next(c for c in layout(second) if c in {"colour", "animal"})
    fresh = snapshot()
    reject("fill", target=one(fresh, "button")["ref"], text="Blue Fox")
    reject("press", target=one(fresh, next_field)["ref"])
    send("fill", target=one(snapshot(), next_field)["ref"], text="W" * 32)
    snapshot(lambda s: one(s, next_field)["filled"])
    for _ in range(4):
        send("open", keys=["shape"])
    reject("open", why=("limit",), keys=["shape"])
    for _ in range(4):
        send("close")
    send("close")
    restored = snapshot(lambda s: s["tab"] == first and s["tabs"] == 1)
    assert one(restored, "flag")["checked"]
    send("navigate", keys=["shape"])
    fresh = snapshot(lambda s: layout(s) == ["shape"])
    replaced = one(fresh, "shape")["ref"]
    snapshot()
    reject("fill", target=replaced, text="Square")
    assert not one(snapshot(), "shape")["filled"]
    send("end")
    assert process.wait(timeout=10) == 0
    print("OK: navigation, blocked controls, text limits, focus, fill, press, scroll, tabs, stale references, end")


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("run without -O")
    with tempfile.TemporaryDirectory(dir=os.environ["TMPDIR"]) as home:
        with subprocess.Popen([sys.argv[1], "--local-agent"], text=True,
                              stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                              stderr=subprocess.DEVNULL, env={"HOME": home, "TMPDIR": home, "PATH": "/usr/bin:/bin"}) as child:
            try:
                exercise(child)
            finally:
                if child.poll() is None:
                    child.terminate()
                    child.wait(timeout=5)
