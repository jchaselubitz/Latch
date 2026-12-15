#!/usr/bin/env python3
"""Prompt-to-incident latency of the watchdog, simulated or live (W14).

Each run makes a fresh, never-trusted folder under /tmp, creates a Latch
session there with no viewer attached, and measures:

  * paint   - when the prompt is first on the session's screen (the screen is
              read over the session socket every 5 ms; reading is passive);
  * opened  - when `latch attention watch --json` prints the `opened` event.

It reports paint-to-incident and launch-to-incident, p50 and p95, and every
run that produced no incident within the timeout. Everything runs in a
throwaway LATCH_HOME with a Desktop-like environment (nothing inherited from
the shell that runs it), watchdog mode `shadow`, and each session is stopped
after its run. Nothing is typed into any session.

Simulated (a script paints a recorded or synthetic screen):

    python3 docs/verification/tools/watchdog_latency.py --agent claude --runs 20
    python3 docs/verification/tools/watchdog_latency.py --agent codex --runs 20

Live (the owner's step: the real agent, which shows its trust prompt in the
fresh folder; no prompt is answered and nothing is sent to a model):

    python3 docs/verification/tools/watchdog_latency.py --agent claude --live --runs 20
    python3 docs/verification/tools/watchdog_latency.py --agent codex --live --runs 20

With --capture DIR the final screen of each live run that produced no
incident is saved as text in DIR for diagnosis. Screen text can name the
folder; the folders are random /tmp names.
"""

from __future__ import annotations

import argparse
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
import threading
import time
from pathlib import Path

REPO = Path(__file__).resolve().parents[3]

SIMULATED = {
    "claude": REPO / "fixtures/vt/claude-code-trust-prompt/input.bin",
    "codex": REPO / "fixtures/vt/wd-codex-trust-100x30/input.bin",
}
# Text that shows the blocking prompt (trust dialog, or Codex's update prompt)
# is on screen, per agent.
MARKERS = {
    "claude": ["trust this folder", "one you trust"],
    "codex": ["trust the contents of this directory", "Do you trust", "Trust this folder?", "Update available"],
}


def snapshot_text(socket_path: str) -> str:
    try:
        sock = socket.socket(socket.AF_UNIX)
        sock.settimeout(1)
        sock.connect(socket_path)
        body = json.dumps({"op": "snapshot", "format": "text", "scrollback_lines": 0}).encode()
        sock.sendall(struct.pack(">I", len(body)) + body)
        header = b""
        while len(header) < 4:
            chunk = sock.recv(4 - len(header))
            if not chunk:
                return ""
            header += chunk
        (length,) = struct.unpack(">I", header)
        data = b""
        while len(data) < length:
            chunk = sock.recv(length - len(data))
            if not chunk:
                return ""
            data += chunk
        sock.close()
        return json.loads(data).get("text") or ""
    except (OSError, ValueError):
        return ""


class Lab:
    def __init__(self, latch: Path, latchd: Path, agent_path: str | None) -> None:
        self.latch = latch
        self.latchd = latchd
        self.root = Path(tempfile.mkdtemp(prefix="lwl-", dir="/tmp"))
        self.home = self.root / "h"
        (self.home / "sessions").mkdir(parents=True)
        os.chmod(self.home, 0o700)
        (self.home / "config.toml").write_text('attention.watchdog = "shadow"\n')
        path = "/usr/bin:/bin:/usr/sbin:/sbin"
        if agent_path:
            path = f"{Path(agent_path).parent}:{path}"
        self.env = {
            "PATH": path,
            "HOME": os.environ["HOME"],
            "USER": os.environ.get("USER", ""),
            "SHELL": "/bin/zsh",
            "LANG": "en_US.UTF-8",
            "TERM": "xterm-256color",
            "TMPDIR": str(self.root),
            "LATCH_HOME": str(self.home),
            "LATCH_LATCHD_BIN": str(self.latchd),
            "LATCHD_SOCKET_DIR": str(self.root / "s"),
        }

    def run(self, *args: str, stdin: str | None = None) -> subprocess.CompletedProcess:
        return subprocess.run(
            [str(self.latch), *args], input=stdin, capture_output=True, text=True,
            env=self.env, timeout=60, check=False,
        )

    def create(self, argv: list[str], cwd: Path) -> str:
        manifest = {
            "format_version": 1,
            "launch": {
                "argv": argv,
                "cwd": str(cwd),
                "env": {},
                "inherit_env": True,
                "size": {"cols": 100, "rows": 30},
            },
            "display": {"name": "latency", "source": {"kind": "test"}},
        }
        done = self.run("create", "--manifest-file", "-", "--json", stdin=json.dumps(manifest))
        if done.returncode != 0:
            raise SystemExit(f"latch create failed: {done.stderr}")
        return json.loads(done.stdout)["session"]["id"]

    def socket_of(self, session: str) -> str:
        record = self.home / "sessions" / session / "kernel.json"
        deadline = time.time() + 5
        while time.time() < deadline:
            try:
                return json.loads(record.read_text())["socket"]
            except (OSError, ValueError, KeyError):
                time.sleep(0.01)
        raise SystemExit("no kernel record")

    def cursor(self) -> str:
        done = self.run("attention", "list", "--json")
        return json.loads(done.stdout)["asOf"]

    def close(self) -> None:
        self.run("stop", "--all", "--yes")
        try:
            pid = int((self.home / "watchdog/headless.pid").read_text().strip())
            os.kill(pid, signal.SIGTERM)
        except (OSError, ValueError):
            pass
        time.sleep(1)
        subprocess.run(["pkill", "-f", str(self.root)], check=False)
        shutil.rmtree(self.root, ignore_errors=True)


def one_run(lab: Lab, agent: str, argv: list[str], timeout: float, capture: Path | None, index: int,
            git: bool = False) -> dict:
    folder = Path(tempfile.mkdtemp(prefix="untrusted-", dir="/tmp"))
    if git:
        subprocess.run(["git", "init", "-q", str(folder)], check=True)
    cursor = lab.cursor()
    launched = time.time()
    session = lab.create(argv, folder)
    socket_path = lab.socket_of(session)

    opened: dict = {}
    watch = subprocess.Popen(
        [str(lab.latch), "attention", "watch", "--json", "--after", cursor, "--timeout", str(int(timeout) + 5)],
        stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True, env=lab.env,
    )

    def read() -> None:
        for line in watch.stdout:
            try:
                event = json.loads(line)
            except ValueError:
                continue
            if event.get("type") == "opened" and event.get("sessionRef") == session:
                opened["at"] = time.time()
                opened["category"] = event.get("category")
                opened["summary"] = event.get("summary")
                return

    reader = threading.Thread(target=read, daemon=True)
    reader.start()

    painted = None
    text = ""
    deadline = launched + timeout
    while time.time() < deadline and "at" not in opened:
        text = snapshot_text(socket_path)
        if painted is None and any(marker in text for marker in MARKERS[agent]):
            painted = time.time()
        time.sleep(0.005)
    reader.join(timeout=1)
    watch.kill()
    watch.wait()
    if painted is None:
        text = snapshot_text(socket_path)
        if any(marker in text for marker in MARKERS[agent]):
            painted = time.time()
    result = {
        "run": index,
        "painted_after_launch_s": None if painted is None else round(painted - launched, 3),
        "incident": "at" in opened,
        "category": opened.get("category"),
        "summary": opened.get("summary"),
    }
    if "at" in opened:
        result["launch_to_incident_s"] = round(opened["at"] - launched, 3)
        if painted is not None:
            result["paint_to_incident_s"] = round(opened["at"] - painted, 3)
    elif capture is not None:
        capture.mkdir(parents=True, exist_ok=True)
        (capture / f"{agent}-run{index:02}.txt").write_text(text)
    lab.run("stop", session, "--force")
    lab.run("remove", session, "--force")
    shutil.rmtree(folder, ignore_errors=True)
    return result


def summary(values: list[float]) -> dict:
    if not values:
        return {}
    ordered = sorted(values)
    p95 = ordered[min(len(ordered) - 1, int(round(0.95 * (len(ordered) - 1))))]
    return {"n": len(values), "p50": round(statistics.median(values), 3), "p95": round(p95, 3), "max": round(max(values), 3)}


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--agent", choices=["claude", "codex"], required=True)
    parser.add_argument("--live", action="store_true", help="run the installed agent instead of a recorded screen")
    parser.add_argument("--agent-path", help="the agent executable for --live (default: found on PATH)")
    parser.add_argument("--fixture", help="a fixtures/vt case to replay instead of the agent's default simulated screen")
    parser.add_argument("--git", action="store_true",
                        help="make each run folder a git repository (Codex asks about trust only there)")
    parser.add_argument("--agent-arg", action="append", default=[],
                        help="an argument for the live agent; repeat for more (e.g. -c check_for_update_on_startup=false for codex)")
    parser.add_argument("--runs", type=int, default=20)
    parser.add_argument("--timeout", type=float, default=15.0)
    parser.add_argument("--latch", type=Path, default=REPO / "target/release/latch")
    parser.add_argument("--latchd", type=Path, default=REPO / "target/release/latchd")
    parser.add_argument("--capture", type=Path)
    args = parser.parse_args()

    agent_path = None
    if args.live:
        agent_path = args.agent_path or shutil.which(args.agent)
        if not agent_path:
            raise SystemExit(f"{args.agent} is not on PATH; pass --agent-path")
        version = subprocess.run([agent_path, "--version"], capture_output=True, text=True, check=False)
        print(json.dumps({"agent": args.agent, "path": agent_path, "version": version.stdout.strip()}), flush=True)

    lab = Lab(args.latch.resolve(), args.latchd.resolve(), agent_path)
    try:
        if args.live:
            argv = [agent_path, *args.agent_arg]
        else:
            script = lab.root / "bin" / args.agent
            script.parent.mkdir(parents=True, exist_ok=True)
            screen = REPO / "fixtures/vt" / args.fixture / "input.bin" if args.fixture else SIMULATED[args.agent]
            script.write_text(f"#!/bin/sh\ncat '{screen}'\nexec sleep 600\n")
            script.chmod(0o755)
            argv = [str(script)]
        results = []
        for index in range(1, args.runs + 1):
            result = one_run(lab, args.agent, argv, args.timeout, args.capture, index, args.git)
            results.append(result)
            print(json.dumps(result), flush=True)
        paint = [r["paint_to_incident_s"] for r in results if "paint_to_incident_s" in r]
        launch = [r["launch_to_incident_s"] for r in results if "launch_to_incident_s" in r]
        print(json.dumps({
            "agent": args.agent,
            "mode": "live" if args.live else "simulated",
            "runs": len(results),
            "missed": sum(1 for r in results if not r["incident"]),
            "never_painted": sum(1 for r in results if r["painted_after_launch_s"] is None),
            "paint_to_incident_s": summary(paint),
            "launch_to_incident_s": summary(launch),
            "over_5s": sum(1 for value in paint if value > 5),
            "load_average": os.getloadavg(),
        }), flush=True)
    finally:
        lab.close()


if __name__ == "__main__":
    main()
