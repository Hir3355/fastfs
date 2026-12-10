"""Windows: compare native DLL execution vs fastsh's reported built-in time.

Usage: python tests/compare-search-engines.py OLD.dll NEW.dll fastsh.exe [pairs]
Uses generated files, two already-loaded DLLs and an initialized stdio server.
No global MCP configuration, workspace index or process startup is timed.
"""
import argparse
import ctypes as c
import json
import os
from pathlib import Path
import random
import re
import statistics
import struct
import subprocess
import tempfile
import time


class Native:
    def __init__(self, path):
        self.dll = c.WinDLL(str(path.resolve(strict=True)))
        callback = c.WINFUNCTYPE(c.c_int, c.c_void_p, c.c_size_t, c.c_void_p)
        self.execute = self.dll.fastfs_execute_v2
        self.execute.argtypes = [c.c_char_p, c.c_size_t, callback, c.c_void_p]
        self.execute.restype = c.c_int

        def receive(ptr, size, _):
            chunk = c.string_at(ptr, size)
            if chunk[0] not in (1, 2):
                return 0
            n, = struct.unpack_from("<I", chunk, 1)
            pos = 5
            for _ in range(n):
                if chunk[0] == 1:
                    pos += 20
                length, = struct.unpack_from("<I", chunk, pos)
                pos += 4
                self.lines.append(chunk[pos:pos + length].decode())
                pos += length
            return 0
        self.receive = callback(receive)

    def run(self, request):
        self.lines = []
        now = time.perf_counter_ns()
        code = self.execute(request, len(request), self.receive, None)
        elapsed = (time.perf_counter_ns() - now) / 1e6
        if code:
            raise RuntimeError(f"FastFs exit {code}")
        return self.lines, elapsed


def pack(argv):
    return (b"FFS1" + struct.pack("<I", len(argv)) +
            b"".join(struct.pack("<I", len(a)) + a for a in (s.encode() for s in argv)))


def compare(args, folder):
    folder = Path(folder)
    tree = folder / "tree"
    tree.mkdir()
    for i in range(1024):
        sub = tree / str(i)
        sub.mkdir()
        (sub / ("match-line.txt" if i % 16 == 0 else "other")).touch()
    logs = folder / "logs"
    logs.mkdir()
    record = ('{"text":"日本語 and ordinary text ' + "x" * 730 + '"}\n').encode()
    block = record * 4096
    for i in range(32):
        with (logs / f"session-{i:02d}.jsonl").open("wb") as f:
            f.write(block)
            if i % 8 == 0:
                f.write(b'{"text":"wXSqlite"}\n')
            f.write(block)
    pattern = "wxsqlite|line-hq02-viewer|wxsqlite3|sqlite3mc"
    paths = sorted(str(p.relative_to(folder)).replace("\\", "/") for p in tree.glob("*/match-line.txt"))
    logs_expected = [f"logs/session-{i:02d}.jsonl" for i in range(0, 32, 8)]
    cases = [
        ("find (1024 dirs)", ["find", "tree", "-name", "*line*"], "find tree -name '*line*'", paths),
        ("rg (%.1f MiB)" % (32 * 2 * len(block) / 2**20),
         ["rg", "-n", "-i", "-m", "1", "-g", "*.jsonl", "-l", pattern, "logs"],
         f"rg -n -i -m 1 -g '*.jsonl' -l '{pattern}' logs", logs_expected),
    ]
    native = [Native(args.old), Native(args.new)]
    exe = str(args.fastsh.resolve(strict=True))
    saved = Path.cwd()
    os.chdir(folder)
    rng = random.Random(491)
    try:
        with subprocess.Popen([exe, "mcp"], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                              env={**os.environ, "FASTSH_NO_METRICS": "1"}, creationflags=subprocess.CREATE_NO_WINDOW) as p:
            def rpc(method, params, ident=None):
                p.stdin.write((json.dumps({"jsonrpc":"2.0","method":method,"params":params,
                                           **({"id":ident} if ident is not None else {})})+"\n").encode())
                p.stdin.flush()
                if ident is not None:
                    msg = json.loads(p.stdout.readline())
                    if msg.get("id") != ident or "error" in msg:
                        raise RuntimeError(str(msg))
                    return msg["result"]
            try:
                rpc("initialize", {"clientInfo":{"name":"bench","version":"1"},"protocolVersion":"2025-11-25","capabilities":{}}, 1)
                rpc("notifications/initialized", {})
                before = time.perf_counter()
                for name, argv, cmd, expected in cases:
                    req = pack(argv)
                    times = [[], [], []]
                    for i in range(args.pairs + 1):
                        order = list(range(3))
                        rng.shuffle(order)
                        for j in order:
                            if j != 2:
                                rows, ms = native[j].run(req)
                            else:
                                v = rpc("tools/call", {"name":"run","arguments":{"cmd":cmd,"cwd":str(folder),
                                        "max_output_bytes":0,"timeout_ms":60000}}, 2+i)
                                body = v["content"][0]["text"].splitlines()
                                m = re.match(r"^\[([\d.]+)ms · built-in", body[-1])
                                if v.get("isError") or not m:
                                    raise RuntimeError(repr(body[-2:]))
                                rows, ms = body[:-1], float(m[1])
                            actual = sorted(s.replace("\\", "/").removeprefix("./") for s in rows)
                            if actual != expected:
                                raise ValueError(f"{name} engine={j} expected={len(expected)} got={len(actual)} {actual[:2]}")
                            if i:
                                times[j].append(ms)
                    print(name, "matches", len(expected), "median ms (old DLL, new DLL, fastsh built-in)",
                          [round(statistics.median(s), 3) for s in times], flush=True)
                print("measured window seconds", round(time.perf_counter() - before, 2))
            finally:
                p.stdin.close()
                try:
                    p.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    p.kill()
    finally:
        os.chdir(saved)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    for key in ("old", "new", "fastsh"):
        parser.add_argument(key, type=Path)
    parser.add_argument("pairs", type=int, nargs="?", default=9)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="fastfs-compare-") as fixture:
        compare(args, fixture)
