"""Windows: compare native DLL execution vs fastsh's reported built-in time.

Usage: python tests/compare-search-engines.py OLD.dll NEW.dll fastsh.exe [pairs] [--fastfs-mcp fastfs.exe]
Uses generated files, two already-loaded DLLs and an initialized stdio server.
The optional second server adds client-clock round trips for both MCP engines.
No global MCP configuration, workspace index or process startup is timed.
"""
import argparse
from contextlib import ExitStack, contextmanager
import ctypes as c
import json
import math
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
            if chunk == b"\x05\x00\x00\x00\x00":  # rg status: matches, no error
                return 0
            if chunk[0] not in (1, 2):
                self.bad_frame = chunk[0]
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
        self.bad_frame = None
        now = time.perf_counter_ns()
        code = self.execute(request, len(request), self.receive, None)
        elapsed = (time.perf_counter_ns() - now) / 1e6
        if code or self.bad_frame is not None:
            raise RuntimeError(f"FastFs exit {code}, unexpected frame {self.bad_frame}")
        return self.lines, elapsed


def pack(argv):
    return (b"FFS1" + struct.pack("<I", len(argv)) +
            b"".join(struct.pack("<I", len(a)) + a for a in (s.encode() for s in argv)))


@contextmanager
def mcp_server(exe):
    with subprocess.Popen([str(exe), "mcp"], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                          env={**os.environ, "FASTSH_NO_METRICS": "1"},
                          creationflags=subprocess.CREATE_NO_WINDOW) as proc:
        seq = 0
        def rpc(method, params, notification=False):
            nonlocal seq
            seq += 1
            msg = {"jsonrpc":"2.0", "method":method, "params":params}
            if not notification:
                msg["id"] = seq
            proc.stdin.write((json.dumps(msg) + "\n").encode())
            proc.stdin.flush()
            if not notification:
                reply = json.loads(proc.stdout.readline())
                if reply.get("id") != seq or "error" in reply:
                    raise RuntimeError(str(reply))
                return reply["result"]
        try:
            rpc("initialize", {"clientInfo":{"name":"bench","version":"1"},
                               "protocolVersion":"2025-11-25","capabilities":{}})
            rpc("notifications/initialized", {}, True)
            yield rpc
        finally:
            proc.stdin.close()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()


def sign_test(label, lhs, rhs):
    wins = sum(a < b for a, b in zip(lhs, rhs))
    losses = sum(a > b for a, b in zip(lhs, rhs))
    n = wins + losses
    p = min(1, 2 * sum(math.comb(n, k) for k in range(min(wins, losses) + 1)) / 2**n)
    print(f"  {label}: {wins} wins / {losses} losses / {len(lhs)-n} ties; "
          f"paired sign test (two-sided) p={p:.3g}", flush=True)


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
    # The search engines need the same matches, but only FastFs promises to
    # retain its original depth-first find order. Verify that without sorting.
    find_order = None
    cases = [
        ("find (1024 dirs)", ["find", "tree", "-name", "*line*"], "find tree -name '*line*'", paths),
        ("rg (%.1f MiB)" % (32 * 2 * len(block) / 2**20),
         ["rg", "-n", "-i", "-m", "1", "-g", "*.jsonl", "-l", pattern, "logs"],
         f"rg -n -i -m 1 -g '*.jsonl' -l '{pattern}' logs", logs_expected),
    ]
    native = [Native(args.old), Native(args.new)]
    exe = args.fastsh.resolve(strict=True)
    fastfs_exe = args.fastfs_mcp.resolve(strict=True) if args.fastfs_mcp else None
    saved = Path.cwd()
    os.chdir(folder)
    rng = random.Random(491)
    try:
        with ExitStack() as stack:
            fastsh_rpc = stack.enter_context(mcp_server(exe))
            fastfs_rpc = stack.enter_context(mcp_server(fastfs_exe)) if fastfs_exe else None
            before = time.perf_counter()
            for name, argv, cmd, expected in cases:
                req = pack(argv)
                times = [[], [], []]
                round_trips = [[], []]
                # -l already takes a maximum of one match per file.
                fastfs_args = ({"path":"tree", "name":"*line*"} if argv[0] == "find" else
                               {"path":"logs","glob":"*.jsonl","pattern":pattern,
                                "ignoreCase":True,"filesWithMatches":True})
                for i in range(args.pairs + 1):
                    order = list(range(4 if fastfs_rpc else 3))
                    rng.shuffle(order)
                    for j in order:
                        if j < 2:
                            rows, ms = native[j].run(req)
                        else:
                            t0 = time.perf_counter_ns()
                            if j == 2:
                                v = fastsh_rpc("tools/call", {"name":"run","arguments":{"cmd":cmd,
                                        "cwd":str(folder),"max_output_bytes":0,"timeout_ms":60000}})
                            else:
                                v = fastfs_rpc("tools/call", {"name":argv[0],"arguments":fastfs_args})
                            rtt = (time.perf_counter_ns() - t0) / 1e6
                            if v.get("isError") or len(v["content"]) != 1:
                                raise RuntimeError(str(v))
                            body = v["content"][0]["text"].splitlines()
                            if j == 2:
                                m = re.match(r"^\[([\d.]+)ms · built-in", body[-1])
                                if not m:
                                    raise RuntimeError(repr(body[-2:]))
                                rows, ms = body[:-1], float(m[1])
                            else:
                                rows = body
                            if i:
                                round_trips[j-2].append(rtt)
                        normalized = [s.replace("\\", "/").removeprefix("./") for s in rows]
                        if argv[0] == "find" and j != 2:
                            if find_order is None:
                                find_order = normalized
                            elif normalized != find_order:
                                raise ValueError("FastFs find traversal order changed")
                        actual = sorted(normalized)
                        if actual != expected:
                            raise ValueError(f"{name} engine={j} expected={len(expected)} got={len(actual)} {actual[:2]}")
                        if i and j < 3:
                            times[j].append(ms)
                print(name, "matches", len(expected), "median ms (old DLL, new DLL, fastsh built-in)",
                      [round(statistics.median(s), 3) for s in times], flush=True)
                sign_test("new DLL vs fastsh built-in", times[1], times[2])
                if fastfs_rpc:
                    print("  MCP round trip median ms (new FastFs, fastsh)",
                          [round(statistics.median(s), 3) for s in reversed(round_trips)], flush=True)
                    sign_test("FastFs MCP vs fastsh MCP", round_trips[1], round_trips[0])
            print("measured window seconds", round(time.perf_counter() - before, 2))
    finally:
        os.chdir(saved)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    for key in ("old", "new", "fastsh"):
        parser.add_argument(key, type=Path)
    parser.add_argument("pairs", type=int, nargs="?", default=9)
    parser.add_argument("--fastfs-mcp", type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="fastfs-compare-") as fixture:
        compare(args, fixture)
