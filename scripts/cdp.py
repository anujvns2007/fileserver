#!/usr/bin/env python3
"""Minimal Chrome DevTools Protocol client over a raw WebSocket (no deps).

Usage:
  python3 scripts/cdp.py list
  python3 scripts/cdp.py eval <url-substring> <js-expression>
  python3 scripts/cdp.py screenshot <url-substring> <out.png>
"""
import base64
import hashlib
import json
import os
import socket
import struct
import sys
import urllib.parse
import urllib.request

CDP_HOST = os.environ.get("CDP_HOST", "127.0.0.1")
CDP_PORT = int(os.environ.get("CDP_PORT", "9222"))


def http_json(path):
    with urllib.request.urlopen(f"http://{CDP_HOST}:{CDP_PORT}{path}", timeout=10) as r:
        return json.loads(r.read().decode())


class WS:
    def __init__(self, url):
        u = urllib.parse.urlparse(url)
        self.sock = socket.create_connection((u.hostname, u.port), timeout=60)
        key = base64.b64encode(os.urandom(16)).decode()
        path = u.path + ("?" + u.query if u.query else "")
        req = (
            f"GET {path} HTTP/1.1\r\nHost: {u.hostname}:{u.port}\r\n"
            f"Upgrade: websocket\r\nConnection: Upgrade\r\n"
            f"Sec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
        )
        self.sock.sendall(req.encode())
        buf = b""
        while b"\r\n\r\n" not in buf:
            buf += self.sock.recv(4096)
        self.buf = buf.split(b"\r\n\r\n", 1)[1]

    def send(self, text):
        data = text.encode()
        mask = os.urandom(4)
        hdr = bytearray([0x81])
        n = len(data)
        if n < 126:
            hdr.append(0x80 | n)
        elif n < 65536:
            hdr.append(0x80 | 126)
            hdr += struct.pack(">H", n)
        else:
            hdr.append(0x80 | 127)
            hdr += struct.pack(">Q", n)
        hdr += mask
        masked = bytes(b ^ mask[i % 4] for i, b in enumerate(data))
        self.sock.sendall(bytes(hdr) + masked)

    def _read(self, n):
        while len(self.buf) < n:
            chunk = self.sock.recv(65536)
            if not chunk:
                raise ConnectionError("closed")
            self.buf += chunk
        out, self.buf = self.buf[:n], self.buf[n:]
        return out

    def recv(self):
        while True:
            b1, b2 = self._read(2)
            opcode = b1 & 0x0F
            length = b2 & 0x7F
            if length == 126:
                length = struct.unpack(">H", self._read(2))[0]
            elif length == 127:
                length = struct.unpack(">Q", self._read(8))[0]
            if b2 & 0x80:
                mask = self._read(4)
                payload = bytes(b ^ mask[i % 4] for i, b in enumerate(self._read(length)))
            else:
                payload = self._read(length)
            if opcode == 0x1:
                return payload.decode("utf-8", "replace")
            if opcode == 0x8:
                raise ConnectionError("ws closed")
            if opcode == 0x9:  # ping -> pong
                self.sock.sendall(b"\x8a\x80\x00\x00\x00\x00")

    def call(self, method, params=None, msg_id=1):
        self.send(json.dumps({"id": msg_id, "method": method, "params": params or {}}))
        while True:
            msg = json.loads(self.recv())
            if msg.get("id") == msg_id:
                return msg


def find_tab(url_sub):
    tabs = [t for t in http_json("/json/list") if t.get("type") == "page"]
    for t in tabs:
        if url_sub in t.get("url", ""):
            return t
    return tabs[0] if tabs else None


def eval_js(tab, expr, await_promise=True):
    ws = WS(tab["webSocketDebuggerUrl"])
    res = ws.call(
        "Runtime.evaluate",
        {"expression": expr, "awaitPromise": await_promise, "returnByValue": True},
        1,
    )
    r = res.get("result", {}).get("result", {})
    if "value" in r:
        return r["value"]
    if "description" in r:
        return r["description"]
    return json.dumps(res)[:2000]


def screenshot(tab, out_path):
    ws = WS(tab["webSocketDebuggerUrl"])
    res = ws.call("Page.captureScreenshot", {"format": "png"}, 1)
    data = res["result"]["data"]
    with open(out_path, "wb") as f:
        f.write(base64.b64decode(data))
    return out_path


def main():
    if len(sys.argv) < 2:
        print(__doc__)
        return 1
    cmd = sys.argv[1]
    if cmd == "list":
        for t in http_json("/json/list"):
            print(t.get("type"), "|", t.get("url", "")[:90], "|", t.get("id", "")[:8])
        return 0
    if cmd == "eval":
        tab = find_tab(sys.argv[2])
        if not tab:
            print("no tab")
            return 1
        v = eval_js(tab, sys.argv[3])
        print(v if isinstance(v, str) else json.dumps(v))
        return 0
    if cmd == "screenshot":
        tab = find_tab(sys.argv[2])
        if not tab:
            print("no tab")
            return 1
        print(screenshot(tab, sys.argv[3]))
        return 0
    print("unknown command")
    return 1


if __name__ == "__main__":
    sys.exit(main())
