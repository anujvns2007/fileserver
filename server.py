#!/usr/bin/env python3
"""Tiny LAN file server for pulling photos/documents off a phone browser.

Everything the phone sends is stored content-addressed by its SHA-256 hash under
<dest>/files/, so resending or editing a file name never duplicates data.
"""
import argparse
import errno
import hashlib
import http.server
import json
import os
import re
import socket
import sqlite3
import subprocess
import sys
import threading
import time
import urllib.parse

ROOT = os.path.dirname(os.path.abspath(__file__))
DEFAULT_INDEX = os.path.join(ROOT, "index.html")
CORS = {
    "Access-Control-Allow-Origin": "*",
    "Access-Control-Allow-Methods": "GET, POST, OPTIONS",
    "Access-Control-Allow-Headers": "Content-Type, X-Client-Id",
    "Access-Control-Allow-Private-Network": "true",
}
CHUNK_SIZE = 1024 * 1024
MAX_NAME = 200
BAD_CHARS = re.compile(r'[\x00-\x1f\x7f/\\:*?"<>|]')
BAD_LABEL = re.compile(r'[\x00-\x1f\x7f/\\:*?"<>|]')


def eprint(*a):
    print(*a, file=sys.stderr, flush=True)


def now_human():
    return time.strftime("%Y-%m-%d %H:%M:%S")


def safe_name(name):
    """Filename only: strip any path, drop dangerous chars, keep Unicode."""
    if not isinstance(name, str):
        return None
    name = name.replace("\\", "/").split("/")[-1]
    name = BAD_CHARS.sub("_", name).strip(" .")
    if name in ("", ".", ".."):
        return None
    if len(name) > MAX_NAME:
        stem, dot, ext = name.rpartition(".")
        if dot and len(ext) <= 16:
            name = stem[: MAX_NAME - len(ext) - 1] + "." + ext
        else:
            name = name[:MAX_NAME]
    return name


def safe_label(label, default="unknown"):
    if not isinstance(label, str):
        return default
    label = BAD_LABEL.sub("_", label).strip()
    return label[:80] or default


def human_size(n):
    for unit in ("B", "KB", "MB", "GB", "TB"):
        if n < 1024 or unit == "TB":
            return f"{n:.0f} {unit}" if unit == "B" else f"{n:.1f} {unit}"
        n /= 1024


def lan_addresses():
    addrs = []
    for iface in ("en0", "en1"):
        try:
            out = subprocess.run(
                ["ipconfig", "getifaddr", iface],
                capture_output=True, text=True, timeout=2,
            ).stdout.strip()
            if out and out not in addrs:
                addrs.append(out)
        except Exception:
            pass
    try:
        s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        s.connect(("8.8.8.8", 80))
        ip = s.getsockname()[0]
        s.close()
        if ip not in addrs and not ip.startswith("127."):
            addrs.append(ip)
    except Exception:
        pass
    return addrs


class BodyStream:
    """Buffered reader over a Content-Length body with multipart boundary scanning."""

    def __init__(self, rfile, length):
        self.rfile = rfile
        self.left = length
        self.buf = bytearray()

    def _more(self):
        if self.left <= 0:
            raise ValueError("unexpected end of request body")
        data = self.rfile.read(min(65536, self.left))
        if not data:
            raise ValueError("unexpected end of request body")
        self.left -= len(data)
        self.buf.extend(data)

    def read_line(self):
        while True:
            i = self.buf.find(b"\r\n")
            if i >= 0:
                line = bytes(self.buf[:i])
                del self.buf[:i + 2]
                return line
            if len(self.buf) > 16384:
                raise ValueError("header line too long")
            self._more()

    def read_until_boundary(self, marker, sink):
        """Stream body bytes to sink until marker. Returns True if another part follows."""
        keep = len(marker) - 1
        while True:
            i = self.buf.find(marker)
            if i >= 0:
                if i:
                    sink(bytes(self.buf[:i]))
                del self.buf[:i + len(marker)]
                while len(self.buf) < 2:
                    self._more()
                if self.buf[:2] == b"--":
                    del self.buf[:2]
                    return False
                if self.buf[:2] == b"\r\n":
                    del self.buf[:2]
                    return True
                raise ValueError("malformed multipart boundary")
            if len(self.buf) > keep:
                n = len(self.buf) - keep
                sink(bytes(self.buf[:n]))
                del self.buf[:n]
            self._more()

    def drain(self):
        while self.left > 0:
            data = self.rfile.read(min(65536, self.left))
            if not data:
                break
            self.left -= len(data)


def parse_multipart(rfile, ctype, length, temp_path_factory):
    """Stream a multipart/form-data body. Returns (fields, file_info).

    file_info = {"tmp": path, "name": filename, "mime": ctype, "size": n, "sha256": hex}
    or None if no file part was found.
    """
    m = re.search(r'boundary="?([^";]+)"?', ctype)
    if not m:
        raise ValueError("missing multipart boundary")
    boundary = m.group(1).strip()
    stream = BodyStream(rfile, length)
    first = stream.read_line()
    if first.strip() != b"--" + boundary.encode("latin-1"):
        raise ValueError("malformed multipart body")

    fields = {}
    file_info = None
    marker = b"\r\n--" + boundary.encode("latin-1")
    more = True
    while more:
        headers = {}
        while True:
            raw_line = stream.read_line()
            if raw_line == b"":
                break
            k, _, v = raw_line.partition(b":")
            headers[k.strip().lower().decode("latin-1")] = v.strip().decode("utf-8", "replace")
        disp = headers.get("content-disposition", "")
        nm = re.search(r'name="([^"]*)"', disp)
        field_name = nm.group(1) if nm else ""
        fn = re.search(r'filename="([^"]*)"', disp)
        filename = fn.group(1) if fn else None

        if filename is not None and file_info is None:
            tmp = temp_path_factory()
            digest = hashlib.sha256()
            size = [0]
            with open(tmp, "wb") as fh:
                def sink(chunk, fh=fh, digest=digest, size=size):
                    fh.write(chunk)
                    digest.update(chunk)
                    size[0] += len(chunk)
                more = stream.read_until_boundary(marker, sink)
            file_info = {
                "tmp": tmp,
                "name": filename,
                "mime": headers.get("content-type", "application/octet-stream"),
                "size": size[0],
                "sha256": digest.hexdigest(),
            }
        else:
            chunks = []
            total = [0]

            def sink(chunk, chunks=chunks, total=total):
                total[0] += len(chunk)
                if total[0] > 65536:
                    raise ValueError("form field too large")
                chunks.append(chunk)

            more = stream.read_until_boundary(marker, sink)
            if filename is None:
                fields[field_name] = b"".join(chunks).decode("utf-8", "replace")
    stream.drain()
    return fields, file_info


class Store:
    def __init__(self, dest, db_path):
        self.dest = dest
        self.files_dir = os.path.join(dest, "files")
        self.tmp_dir = os.path.join(dest, ".tmp")
        os.makedirs(self.files_dir, exist_ok=True)
        os.makedirs(self.tmp_dir, exist_ok=True)
        self.db = sqlite3.connect(db_path, check_same_thread=False)
        self.db.execute("PRAGMA journal_mode=WAL")
        self.db.execute(
            """CREATE TABLE IF NOT EXISTS transfers (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                hash TEXT NOT NULL,
                orig_name TEXT NOT NULL,
                category TEXT NOT NULL,
                source_label TEXT NOT NULL,
                size INTEGER NOT NULL,
                mime TEXT NOT NULL,
                client TEXT,
                stored_name TEXT NOT NULL,
                received_at TEXT NOT NULL,
                UNIQUE(hash, source_label)
            )"""
        )
        self.db.commit()
        self.lock = threading.Lock()
        self._seq = 0

    def temp_path(self):
        with self.lock:
            self._seq += 1
            seq = self._seq
        return os.path.join(self.tmp_dir, f"in-{os.getpid()}-{int(time.time() * 1000)}-{seq}")

    def _pick_final_name(self, orig_name, digest):
        candidate = f"{digest[:12]}_{orig_name}"
        if os.path.exists(os.path.join(self.files_dir, candidate)):
            candidate = f"{digest[:16]}_{orig_name}"
        return candidate

    def record(self, tmp_path, digest, orig_name, category, source_label, size, mime, client):
        """Move a fully-received temp file into files/. Returns (duplicate, stored_name)."""
        with self.lock:
            old = self.db.execute(
                "SELECT stored_name FROM transfers WHERE hash=? AND source_label=?",
                (digest, source_label),
            ).fetchone()
            if old:
                self._unlink(tmp_path)
                return True, old[0]
            final_name = self._pick_final_name(orig_name, digest)
            final_path = os.path.join(self.files_dir, final_name)
            if not os.path.exists(final_path):
                try:
                    os.link(tmp_path, final_path)
                except OSError as e:
                    if e.errno not in (errno.EXDEV, errno.EPERM, errno.ENOTSUP, errno.EACCES):
                        raise
                    staged = self.temp_path()
                    try:
                        shutil_copy(tmp_path, staged)
                        os.replace(staged, final_path)
                    except BaseException:
                        self._unlink(staged)
                        raise
            self.db.execute(
                """INSERT INTO transfers
                   (hash, orig_name, category, source_label, size, mime, client, stored_name, received_at)
                   VALUES (?,?,?,?,?,?,?,?,?)""",
                (digest, orig_name, category, source_label, size, mime, client, final_name, now_human()),
            )
            self.db.commit()
            self._unlink(tmp_path)
            return False, final_name

    @staticmethod
    def _unlink(path):
        try:
            os.unlink(path)
        except FileNotFoundError:
            pass

    def existing_hashes(self, source_label):
        with self.lock:
            rows = self.db.execute(
                "SELECT hash FROM transfers WHERE source_label=?", (source_label,)
            ).fetchall()
        return [r[0] for r in rows]

    def list_transfers(self):
        with self.lock:
            rows = self.db.execute(
                "SELECT id, hash, orig_name, category, source_label, size, mime, received_at, stored_name "
                "FROM transfers ORDER BY id DESC"
            ).fetchall()
        return [
            {
                "id": r[0], "hash": r[1], "name": r[2], "category": r[3],
                "source": r[4], "size": r[5], "mime": r[6], "received": r[7],
                "stored_as": r[8],
                "exists": os.path.exists(os.path.join(self.files_dir, r[8])),
            }
            for r in rows
        ]


def shutil_copy(src, dst):
    with open(src, "rb") as a, open(dst, "wb") as b:
        while True:
            chunk = a.read(CHUNK_SIZE)
            if not chunk:
                break
            b.write(chunk)


STORE = None
INDEX_PATH = None


class Handler(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, fmt, *args):
        eprint(f"[{now_human()}] {self.address_string()} {fmt % args}")

    # ---------- helpers ----------
    def _headers(self, status, ctype, length):
        self.send_response(status)
        self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(length))
        for k, v in CORS.items():
            self.send_header(k, v)
        self.send_header("Cache-Control", "no-store")
        self.end_headers()

    def _json(self, status, obj):
        body = json.dumps(obj).encode()
        self._headers(status, "application/json; charset=utf-8", len(body))
        self.wfile.write(body)

    def _error(self, status, message):
        self._json(status, {"ok": False, "error": message})

    # ---------- routing ----------
    def do_OPTIONS(self):
        self.send_response(204)
        for k, v in CORS.items():
            self.send_header(k, v)
        self.send_header("Content-Length", "0")
        self.end_headers()

    def do_GET(self):
        path = urllib.parse.urlsplit(self.path).path
        if path in ("/", "/index.html"):
            try:
                with open(INDEX_PATH, "rb") as f:
                    body = f.read()
            except OSError:
                return self._error(500, "index.html not found next to server.py")
            self._headers(200, "text/html; charset=utf-8", len(body))
            self.wfile.write(body)
            return

        if path == "/api/health":
            return self._json(200, {"ok": True, "files_dir": STORE.files_dir})

        if path == "/api/files":
            items = STORE.list_transfers()
            total = sum(i["size"] for i in items)
            return self._json(200, {"ok": True, "count": len(items), "total_bytes": total, "items": items})

        if path == "/api/received":
            q = urllib.parse.parse_qs(urllib.parse.urlsplit(self.path).query)
            label = safe_label(q.get("source", [""])[0], default="")
            return self._json(200, {"ok": True, "source": label, "hashes": STORE.existing_hashes(label)})

        if path == "/api/download":
            return self._download()

        self._error(404, "not found")

    def do_POST(self):
        path = urllib.parse.urlsplit(self.path).path
        if path == "/api/upload":
            return self._upload()
        self._error(404, "not found")

    # ---------- upload ----------
    def _upload(self):
        ctype = self.headers.get("Content-Type", "")
        if "multipart/form-data" not in ctype:
            self.close_connection = True
            return self._error(400, "multipart/form-data expected")
        try:
            length = int(self.headers.get("Content-Length", "0"))
        except ValueError:
            length = 0
        if length <= 0:
            self.close_connection = True
            return self._error(400, "missing Content-Length")

        tmp_file = None
        try:
            fields, file_info = parse_multipart(self.rfile, ctype, length, STORE.temp_path)
            if file_info is None:
                raise ValueError("no 'file' field in form")
            tmp_file = file_info["tmp"]

            orig_name = safe_name(file_info["name"]) or "unnamed"
            category = safe_label(fields.get("category"), default="file")
            source_label = safe_label(fields.get("source"), default="unknown")
            mime = file_info["mime"].split(";")[0].strip() or "application/octet-stream"
            client = self.headers.get("X-Client-Id", "")[:64]
            declared_size = fields.get("size")
            try:
                declared_size = int(declared_size) if declared_size not in (None, "") else None
            except ValueError:
                declared_size = None
            declared_hash = (fields.get("hash") or "").strip().lower()
            if len(declared_hash) != 64:
                declared_hash = ""

            digest = file_info["sha256"]
            size = file_info["size"]
            if declared_size is not None and declared_size != size:
                raise ValueError(f"size mismatch (expected {declared_size}, got {size})")
            if declared_hash and declared_hash != digest:
                raise ValueError("hash mismatch")

            dup, stored_as = STORE.record(
                tmp_file, digest, orig_name, category, source_label, size, mime, client
            )
            tmp_file = None
            self._json(200, {
                "ok": True, "hash": digest, "name": orig_name, "category": category,
                "source": source_label, "size": size, "mime": mime,
                "duplicate": dup, "stored_as": stored_as,
            })
        except (ConnectionResetError, BrokenPipeError):
            self.log_message("client disconnected during upload")
            self.close_connection = True
        except ValueError as e:
            self.log_message("rejected upload: %s", e)
            self.close_connection = True
            try:
                self._error(400, str(e))
            except Exception:
                pass
        except Exception as e:
            eprint(f"[{now_human()}] upload error: {e!r}")
            self.close_connection = True
            try:
                self._error(500, f"server error: {e}")
            except Exception:
                pass
        finally:
            if tmp_file:
                Store._unlink(tmp_file)

    # ---------- download ----------
    def _download(self):
        q = urllib.parse.parse_qs(urllib.parse.urlsplit(self.path).query)
        stored = safe_name(q.get("name", [""])[0])
        if not stored:
            return self._error(400, "name required")
        base = os.path.abspath(STORE.files_dir)
        target = os.path.abspath(os.path.join(base, stored))
        if os.path.dirname(target) != base:
            return self._error(400, "invalid name")
        try:
            f = open(target, "rb")
        except OSError:
            return self._error(404, "not found")
        with f:
            size = os.path.getsize(target)
            self.send_response(200)
            self.send_header("Content-Type", "application/octet-stream")
            self.send_header("Content-Length", str(size))
            ascii_name = stored.encode("ascii", "replace").decode("ascii").replace('"', "_")
            quoted = urllib.parse.quote(stored, safe="")
            self.send_header(
                "Content-Disposition",
                f'attachment; filename="{ascii_name}"; filename*=UTF-8\'\'{quoted}',
            )
            for k, v in CORS.items():
                self.send_header(k, v)
            self.end_headers()
            while True:
                chunk = f.read(CHUNK_SIZE)
                if not chunk:
                    break
                self.wfile.write(chunk)


def main():
    global STORE, INDEX_PATH
    ap = argparse.ArgumentParser(description="LAN file receiver for phones")
    ap.add_argument("--port", type=int, default=8765)
    ap.add_argument("--dest", default=os.path.join(ROOT, "uploads"))
    ap.add_argument("--index", default=DEFAULT_INDEX)
    args = ap.parse_args()

    INDEX_PATH = os.path.abspath(args.index)
    dest = os.path.abspath(args.dest)
    os.makedirs(dest, exist_ok=True)
    STORE = Store(dest, os.path.join(dest, "received.db"))

    class Server(http.server.ThreadingHTTPServer):
        daemon_threads = True
        allow_reuse_address = True
        request_queue_size = 128

    server = Server(("0.0.0.0", args.port), Handler)

    print("=" * 64)
    print("File server is running (no auth, LAN use only)")
    print(f"Received files: {STORE.files_dir}")
    print("Open on your phone (same Wi-Fi):")
    for ip in lan_addresses():
        print(f"    http://{ip}:{args.port}")
    print(f"    http://localhost:{args.port}   (this computer)")
    print("Press Ctrl+C to stop.")
    print("=" * 64)
    sys.stdout.flush()

    try:
        server.serve_forever()
    except KeyboardInterrupt:
        print("\nStopped.")


if __name__ == "__main__":
    main()
