"""Tiny WebSocket client (RFC 6455, text frames, client side) for the DevTools protocol."""
import base64
import json
import os
import socket
import struct
import time
from urllib.parse import urlparse


class WsError(Exception):
    pass


class WebSocket:
    def __init__(self, url, timeout=60.0):
        u = urlparse(url)
        if u.scheme != "ws":
            raise WsError("only ws:// supported")
        self.sock = socket.create_connection((u.hostname, u.port or 80), timeout=timeout)
        self.sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        self.buf = b""
        key = base64.b64encode(os.urandom(16)).decode()
        path = u.path or "/"
        if u.query:
            path += "?" + u.query
        # Chrome rejects connections with an Origin header unless allowed, so send none.
        req = ("GET %s HTTP/1.1\r\nHost: %s:%d\r\nUpgrade: websocket\r\n"
               "Connection: Upgrade\r\nSec-WebSocket-Key: %s\r\n"
               "Sec-WebSocket-Version: 13\r\n\r\n" % (path, u.hostname, u.port or 80, key))
        self.sock.sendall(req.encode())
        head = self._read_until(b"\r\n\r\n")
        if b" 101 " not in head.split(b"\r\n")[0]:
            raise WsError("handshake failed: %r" % head[:200])

    def _read_until(self, marker):
        while marker not in self.buf:
            chunk = self.sock.recv(65536)
            if not chunk:
                raise WsError("connection closed during handshake")
            self.buf += chunk
        i = self.buf.index(marker) + len(marker)
        head, self.buf = self.buf[:i], self.buf[i:]
        return head

    def _need(self, n):
        while len(self.buf) < n:
            chunk = self.sock.recv(1 << 20)
            if not chunk:
                raise WsError("connection closed")
            self.buf += chunk
        out, self.buf = self.buf[:n], self.buf[n:]
        return out

    def _send_frame(self, opcode, payload):
        hdr = bytearray([0x80 | opcode])
        n = len(payload)
        if n < 126:
            hdr.append(0x80 | n)
        elif n < 65536:
            hdr.append(0x80 | 126)
            hdr += struct.pack(">H", n)
        else:
            hdr.append(0x80 | 127)
            hdr += struct.pack(">Q", n)
        mask = os.urandom(4)
        hdr += mask
        # XOR mask via big-int trick (fast for large payloads)
        if n:
            m = (mask * (n // 4 + 1))[:n]
            masked = (int.from_bytes(payload, "big") ^ int.from_bytes(m, "big")).to_bytes(n, "big")
        else:
            masked = b""
        self.sock.sendall(bytes(hdr) + masked)

    def send_json(self, obj):
        self._send_frame(0x1, json.dumps(obj).encode())

    def recv_message(self, timeout=None):
        """Return the next complete text message (handles fragmentation, ping)."""
        if timeout is not None:
            self.sock.settimeout(timeout)
        parts = []
        while True:
            b0, b1 = self._need(2)
            fin, opcode = b0 & 0x80, b0 & 0x0F
            n = b1 & 0x7F
            if n == 126:
                n = struct.unpack(">H", self._need(2))[0]
            elif n == 127:
                n = struct.unpack(">Q", self._need(8))[0]
            if b1 & 0x80:  # servers must not mask, but tolerate it
                mask = self._need(4)
                data = bytes(c ^ mask[i % 4] for i, c in enumerate(self._need(n)))
            else:
                data = self._need(n)
            if opcode == 0x9:
                self._send_frame(0xA, data)
                continue
            if opcode == 0xA:
                continue
            if opcode == 0x8:
                raise WsError("closed by peer")
            parts.append(data)
            if fin:
                return b"".join(parts).decode("utf-8", "replace")

    def close(self):
        try:
            self._send_frame(0x8, b"")
        except Exception:
            pass
        try:
            self.sock.close()
        except Exception:
            pass


class Cdp:
    """Blocking DevTools protocol session over a WebSocket."""

    def __init__(self, ws_url, timeout=120.0):
        self.ws = WebSocket(ws_url)
        self.timeout = timeout
        self.next_id = 0
        self.events = []

    def call(self, method, params=None, timeout=None):
        self.next_id += 1
        mid = self.next_id
        self.ws.send_json({"id": mid, "method": method, "params": params or {}})
        deadline = time.monotonic() + (timeout or self.timeout)
        while True:
            left = deadline - time.monotonic()
            if left <= 0:
                raise WsError("timeout waiting for %s" % method)
            msg = json.loads(self.ws.recv_message(timeout=left))
            if msg.get("id") == mid:
                if "error" in msg:
                    raise WsError("%s: %s" % (method, msg["error"]))
                return msg.get("result", {})
            if "method" in msg:
                self.events.append((time.perf_counter(), msg))

    def wait_event(self, name, timeout=None):
        """Return (perf_counter timestamp, params) of the first matching event."""
        deadline = time.monotonic() + (timeout or self.timeout)
        for i, (t, ev) in enumerate(self.events):
            if ev["method"] == name:
                del self.events[i]
                return t, ev.get("params", {})
        while True:
            left = deadline - time.monotonic()
            if left <= 0:
                raise WsError("timeout waiting for event %s" % name)
            msg = json.loads(self.ws.recv_message(timeout=left))
            t = time.perf_counter()
            if "method" in msg:
                if msg["method"] == name:
                    return t, msg.get("params", {})
                self.events.append((t, msg))

    def close(self):
        self.ws.close()
