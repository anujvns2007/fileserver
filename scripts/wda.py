#!/usr/bin/env python3
"""Tiny WebDriverAgent client for the iPhone on the LAN (port 8100).

Usage:
  python3 scripts/wda.py status
  python3 scripts/wda.py screenshot <out.png>
  python3 scripts/wda.py tap <x> <y>            # points (393x852), not pixels
  python3 scripts/wda.py keys <text>
  python3 scripts/wda.py clear-and-type <text>  # select-all + type
  python3 scripts/wda.py url <url>
  python3 scripts/wda.py source <out.xml>
  python3 scripts/wda.py sessions
"""
import base64
import json
import os
import sys
import urllib.request

BASE = os.environ.get("WDA_URL", "http://192.168.70.47:8100")


def call(method, path, data=None, timeout=30):
    body = json.dumps(data).encode() if data is not None else None
    req = urllib.request.Request(BASE + path, data=body, method=method,
                                 headers={"Content-Type": "application/json"} if body else {})
    with urllib.request.urlopen(req, timeout=timeout) as r:
        return json.loads(r.read().decode())


def main():
    if len(sys.argv) < 2:
        print(__doc__)
        return 1
    cmd = sys.argv[1]
    if cmd == "status":
        print(json.dumps(call("GET", "/status"))[:400])
        return 0
    if cmd == "sessions":
        print(json.dumps(call("GET", "/sessions"))[:400])
        return 0
    sid = os.environ.get("WDA_SID")
    if not sid:
        print("Set WDA_SID env var")
        return 1
    B = f"/session/{sid}"
    if cmd == "screenshot":
        d = call("GET", B + "/screenshot")
        open(sys.argv[2], "wb").write(base64.b64decode(d["value"]))
        print(sys.argv[2])
        return 0
    if cmd == "tap":
        x, y = float(sys.argv[2]), float(sys.argv[3])
        call("POST", B + "/wda/tap", {"x": x, "y": y})
        print("tapped", x, y)
        return 0
    if cmd == "keys":
        # Send as individual key events so iOS accepts text into the focused field.
        text = sys.argv[2]
        call("POST", B + "/wda/keys", {"value": list(text)})
        print("typed", len(text), "chars")
        return 0
    if cmd == "clear-and-type":
        text = sys.argv[2]
        call("POST", B + "/wda/keys", {"value": ["\uE009", "a", "\uE003"]})  # cmd+a, delete
        call("POST", B + "/wda/keys", {"value": list(text)})
        print("typed", len(text), "chars")
        return 0
    if cmd == "url":
        call("POST", B + "/url", {"url": sys.argv[2]})
        print("navigated")
        return 0
    if cmd == "source":
        d = call("GET", B + "/source", timeout=60)
        open(sys.argv[2], "w").write(d.get("value", ""))
        print(sys.argv[2], len(d.get("value", "")), "bytes")
        return 0
    print("unknown command")
    return 1


if __name__ == "__main__":
    sys.exit(main())
