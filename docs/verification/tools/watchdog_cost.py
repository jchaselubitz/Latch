#!/usr/bin/env python3
"""Watchdog cost on macOS: idle CPU and memory, keystroke echo, throughput.

Release verification W14, step 7. Runs the real `latch` and `latchd` in a
throwaway LATCH_HOME under /tmp and never touches ~/.latch.

For each session count (default 1, 8 and 32) it creates the sessions with
the watchdog off, measures the session daemons over a window, then turns the
watchdog to shadow, lets a command start the headless owner, waits until
every session is watched and settled, and measures the owner and the
daemons over the same window. Half the sessions (rounded up) are a fake
Claude Code holding the recorded trust prompt, so the owner polls them on
its 2 s candidate cadence; the rest are idle shells on the 10 s cadence.

At the largest count it also measures, with the watchdog off and then on:
  * keystroke echo: one byte written through an attached surface to a
    session whose terminal echoes, timed until the echo comes back
    (200 keystrokes; p50, p95, max);
  * throughput: a session named `claude` (so it is watched as an agent)
    writes fixtures/vt/high-rate-output/input.bin 40 times (about 13.5 MB)
    while a surface drains its output; the child times its own writes.

CPU and resident memory come from proc_pidinfo(PROC_PIDTASKINFO).

    python3 docs/verification/tools/watchdog_cost.py \
        --latch target/release/latch --latchd target/release/latchd
"""

from __future__ import annotations

import argparse
import ctypes
import json
import os
import shutil
import signal
import socket
import statistics
import struct
import subprocess
import sys
import tempfile
import time
from pathlib import Path

REPO = Path(__file__).resolve().parents[3]
TRUST = REPO / "fixtures/vt/claude-code-trust-prompt/input.bin"
HIGH_RATE = REPO / "fixtures/vt/high-rate-output/input.bin"

# ----- per-process CPU and memory (macOS) -----------------------------------

_libproc = ctypes.CDLL("/usr/lib/libproc.dylib")
_libc = ctypes.CDLL("/usr/lib/libSystem.B.dylib")


class _Timebase(ctypes.Structure):
    _fields_ = [("numer", ctypes.c_uint32), ("denom", ctypes.c_uint32)]


_timebase = _Timebase()
_libc.mach_timebase_info(ctypes.byref(_timebase))
PROC_PIDTASKINFO = 4


def task_info(pid: int) -> tuple[float, int] | None:
    """(CPU seconds, resident bytes) of `pid`, or None when it is gone."""
    buffer = ctypes.create_string_buffer(96)
    size = _libproc.proc_pidinfo(pid, PROC_PIDTASKINFO, ctypes.c_uint64(0), buffer, 96)
    if size != 96:
        return None
    _virtual, resident, user, system = struct.unpack_from("<QQQQ", buffer.raw, 0)
    ticks = user + system
    return ticks * _timebase.numer / _timebase.denom / 1e9, resident


def cpu_of(pids: list[int]) -> float:
    return sum((task_info(pid) or (0.0, 0))[0] for pid in pids)


def rss_of(pids: list[int]) -> int:
    return sum((task_info(pid) or (0.0, 0))[1] for pid in pids)


# ----- a throwaway Latch home -----------------------------------------------


class Home:
    def __init__(self, latch: Path, latchd: Path) -> None:
        self.latch = latch
        self.latchd = latchd
        self.root = Path(tempfile.mkdtemp(prefix="lwc-", dir="/tmp"))
        self.home = self.root / "h"
        (self.home / "sessions").mkdir(parents=True)
        os.chmod(self.home, 0o700)
        self.bin = self.root / "bin"
        self.bin.mkdir()
        self.mode("off")

    def env(self) -> dict[str, str]:
        # A Desktop-like environment: nothing from the session this runs in.
        return {
            "PATH": "/usr/bin:/bin:/usr/sbin:/sbin",
            "HOME": os.environ["HOME"],
            "USER": os.environ.get("USER", ""),
            "SHELL": "/bin/sh",
            "LANG": "en_US.UTF-8",
            "TMPDIR": str(self.root),
            "LATCH_HOME": str(self.home),
            "LATCH_LATCHD_BIN": str(self.latchd),
            "LATCHD_SOCKET_DIR": str(self.root / "s"),
        }

    def mode(self, mode: str) -> None:
        (self.home / "config.toml").write_text(f'attention.watchdog = "{mode}"\n')

    def run(self, *args: str, stdin: str | None = None) -> subprocess.CompletedProcess:
        return subprocess.run(
            [str(self.latch), *args],
            input=stdin,
            capture_output=True,
            text=True,
            env=self.env(),
            timeout=60,
            check=False,
        )

    def script(self, name: str, body: str) -> Path:
        directory = self.bin / f"{name}-{len(list(self.bin.iterdir()))}"
        directory.mkdir()
        path = directory / name
        path.write_text("#!/bin/sh\n" + body)
        path.chmod(0o755)
        return path

    def create(self, argv: list[str], cols: int = 100, rows: int = 30) -> str:
        manifest = {
            "format_version": 1,
            "launch": {
                "argv": argv,
                "cwd": str(self.root),
                "env": {},
                "inherit_env": True,
                "size": {"cols": cols, "rows": rows},
            },
            "display": {"name": "cost", "source": {"kind": "test"}},
        }
        done = self.run("create", "--manifest-file", "-", "--json", stdin=json.dumps(manifest))
        if done.returncode != 0:
            raise SystemExit(f"latch create failed: {done.stderr}")
        return json.loads(done.stdout)["session"]["id"]

    def kernel(self, session: str) -> dict:
        return json.loads((self.home / "sessions" / session / "kernel.json").read_text())

    def owner_pid(self) -> int | None:
        try:
            return int((self.home / "watchdog/headless.pid").read_text().strip())
        except (OSError, ValueError):
            return None

    def attention_list(self) -> dict:
        done = self.run("attention", "list", "--json")
        return json.loads(done.stdout) if done.returncode == 0 else {}

    def close(self) -> None:
        self.run("stop", "--all", "--yes")
        pid = self.owner_pid()
        if pid:
            try:
                os.kill(pid, signal.SIGTERM)
            except ProcessLookupError:
                pass
        time.sleep(1)
        subprocess.run(["pkill", "-f", str(self.root)], check=False)
        shutil.rmtree(self.root, ignore_errors=True)


# ----- latchd surface ----------------------------------------------------------


def _frame(sock: socket.socket, value: dict) -> None:
    body = json.dumps(value).encode()
    sock.sendall(struct.pack(">I", len(body)) + body)


def _read_exact(sock: socket.socket, count: int) -> bytes:
    data = b""
    while len(data) < count:
        chunk = sock.recv(count - len(data))
        if not chunk:
            raise ConnectionError("latchd closed the connection")
        data += chunk
    return data


def attach(socket_path: str, cols: int = 100, rows: int = 30) -> socket.socket:
    sock = socket.socket(socket.AF_UNIX)
    sock.connect(socket_path)
    _frame(sock, {"op": "attach", "cols": cols, "rows": rows, "protocol": 1})
    (length,) = struct.unpack(">I", _read_exact(sock, 4))
    reply = json.loads(_read_exact(sock, length))
    if not reply.get("ok"):
        raise SystemExit(f"attach refused: {reply}")
    _read_exact(sock, reply.get("snapshot_len") or 0)
    return sock


def echo_latencies(socket_path: str, count: int = 200) -> list[float]:
    sock = attach(socket_path)
    sock.settimeout(5)
    time.sleep(0.5)
    sock.setblocking(False)
    try:
        while sock.recv(65536):
            pass
    except BlockingIOError:
        pass
    sock.setblocking(True)
    sock.settimeout(5)
    samples = []
    for index in range(count):
        byte = bytes([ord("a") + index % 26])
        started = time.perf_counter()
        sock.sendall(byte)
        seen = b""
        while byte not in seen:
            seen += sock.recv(4096)
        samples.append((time.perf_counter() - started) * 1000)
        time.sleep(0.02)
    sock.close()
    return samples


def throughput(home: Home, repeats: int = 40) -> float:
    """Seconds the child needed to write the fixture `repeats` times."""
    out = home.root / f"tp-{time.time_ns()}"
    body = (
        f"exec /usr/bin/perl -MTime::HiRes=time -e '"
        f'open(F, "<", "{HIGH_RATE}") or die; local $/; my $d = <F>; close F; '
        f"$| = 1; my $s = time; print $d for 1..{repeats}; my $e = time - $s; "
        f'open(O, ">", "{out}") or die; print O $e; close O; sleep 600'
        "'\n"
    )
    script = home.script("claude", body)
    session = home.create([str(script)])
    sock = attach(home.kernel(session)["socket"])
    sock.settimeout(1)
    deadline = time.time() + 120
    while not out.exists() and time.time() < deadline:
        try:
            sock.recv(1 << 20)
        except socket.timeout:
            pass
    sock.close()
    home.run("stop", session, "--force")
    return float(out.read_text()) if out.exists() else float("nan")


# ----- the measurement ----------------------------------------------------------


def percentile(values: list[float], fraction: float) -> float:
    ordered = sorted(values)
    return ordered[min(len(ordered) - 1, int(round(fraction * (len(ordered) - 1))))]


def measure(latch: Path, latchd: Path, count: int, window: float, responsiveness: bool) -> dict:
    home = Home(latch, latchd)
    result: dict = {"sessions": count}
    try:
        prompts = (count + 1) // 2
        sessions = []
        for _ in range(prompts):
            fake = home.script("claude", f"cat '{TRUST}'\nexec sleep 600\n")
            sessions.append(home.create([str(fake)]))
        for _ in range(count - prompts):
            sessions.append(home.create(["/bin/sh", "-c", "exec sleep 600"], 80, 24))
        echo_session = None
        if responsiveness:
            echo = home.script("claude", "stty echo -icanon\nexec sleep 600\n")
            echo_session = home.create([str(echo)])
        daemons = [home.kernel(session)["pid"] for session in sessions]
        time.sleep(5)

        before = cpu_of(daemons)
        time.sleep(window)
        result["daemons_cpu_pct_off"] = 100 * (cpu_of(daemons) - before) / window
        result["daemons_rss_mb"] = rss_of(daemons) / 1e6
        if responsiveness:
            socket_path = home.kernel(echo_session)["socket"]
            samples = echo_latencies(socket_path)
            result["echo_ms_off"] = {
                "p50": statistics.median(samples),
                "p95": percentile(samples, 0.95),
                "max": max(samples),
            }
            result["throughput_s_off"] = throughput(home)

        home.mode("shadow")
        home.attention_list()  # any command starts the owner
        deadline = time.time() + 30
        while time.time() < deadline:
            listed = home.attention_list()
            total = count + (1 if responsiveness else 0)
            if home.owner_pid() and listed.get("capacity", {}).get("watched", 0) >= total:
                break
            time.sleep(0.5)
        owner = home.owner_pid()
        if owner is None:
            raise SystemExit("the headless owner did not start")
        time.sleep(15)
        result["incidents_open"] = len(home.attention_list().get("incidents", []))

        owner_before = cpu_of([owner])
        before = cpu_of(daemons)
        time.sleep(window)
        result["owner_cpu_pct"] = 100 * (cpu_of([owner]) - owner_before) / window
        result["daemons_cpu_pct_on"] = 100 * (cpu_of(daemons) - before) / window
        result["owner_rss_mb"] = rss_of([owner]) / 1e6
        if responsiveness:
            samples = echo_latencies(socket_path)
            result["echo_ms_on"] = {
                "p50": statistics.median(samples),
                "p95": percentile(samples, 0.95),
                "max": max(samples),
            }
            result["throughput_s_on"] = throughput(home)
    finally:
        home.close()
    return result


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--latch", type=Path, default=REPO / "target/release/latch")
    parser.add_argument("--latchd", type=Path, default=REPO / "target/release/latchd")
    parser.add_argument("--counts", default="1,8,32")
    parser.add_argument("--window", type=float, default=30.0)
    args = parser.parse_args()
    counts = [int(value) for value in args.counts.split(",")]
    load = os.getloadavg()
    print(json.dumps({"load_average": load, "cpus": os.cpu_count()}), flush=True)
    for count in counts:
        result = measure(
            args.latch.resolve(), args.latchd.resolve(), count, args.window, count == max(counts)
        )
        result["load_average_after"] = os.getloadavg()
        print(json.dumps(result), flush=True)


if __name__ == "__main__":
    main()
