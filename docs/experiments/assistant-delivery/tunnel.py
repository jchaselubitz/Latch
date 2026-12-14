#!/usr/bin/env python3
"""Run OpenAI tunnel-client against the loopback server without exposing the keys (W2).

    python3 tunnel.py doctor            # tunnel-client doctor --explain
    python3 tunnel.py run               # foreground daemon; Ctrl-C to stop

Reads only OPEN_AI_ORGANIZATION, OPEN_AI_TUNNEL_ID and OPEN_AI_TUNNEL_KEY, from the
environment or else from the repository's git-ignored .env (that file is parsed, not
executed). Values reach tunnel-client through its environment and an env: reference,
never through arguments, and every value is replaced with <NAME> in the output it
prints and in $W2_STATE_DIR/tunnel.log.

Environment: TUNNEL_CLIENT (binary path; default .overlord/tmp/w2-tools/bin/tunnel-client),
W2_MCP_PORT (default 8787), W2_HEALTH_ADDR (default 127.0.0.1:8790).
"""

from __future__ import annotations

import os
import re
import subprocess
import sys

import common as c

NAMES = ("OPEN_AI_ORGANIZATION", "OPEN_AI_TUNNEL_ID", "OPEN_AI_TUNNEL_KEY")
# Anything shaped like a key, tunnel id or organization id, even truncated.
SHAPES = re.compile(r"\b(?:sk-[A-Za-z0-9_*.-]{4,}|tunnel_[A-Za-z0-9*.]{4,}|org-[A-Za-z0-9*.]{4,})")
LINE = re.compile(r"^\s*(?:export\s+)?([A-Z_][A-Z0-9_]*)\s*=\s*(.*?)\s*$")


def load() -> dict[str, str]:
    found = {n: os.environ[n] for n in NAMES if os.environ.get(n)}
    env_file = c.REPO_ROOT / ".env"
    if len(found) < len(NAMES) and env_file.exists():
        for line in env_file.read_text().splitlines():
            m = LINE.match(line)
            if m and m.group(1) in NAMES and m.group(1) not in found:
                v = m.group(2)
                if len(v) >= 2 and v[0] == v[-1] and v[0] in "'\"":
                    v = v[1:-1]
                if v:
                    found[m.group(1)] = v
    missing = [n for n in NAMES if n not in found]
    if missing:
        sys.exit(f"missing: {', '.join(missing)} (set in the environment or .env)")
    return found


def main():
    if len(sys.argv) != 2 or sys.argv[1] not in ("doctor", "run"):
        sys.exit(__doc__)
    vals = load()
    binary = os.environ.get("TUNNEL_CLIENT", str(c.REPO_ROOT / ".overlord/tmp/w2-tools/bin/tunnel-client"))
    port = os.environ.get("W2_MCP_PORT", "8787")
    env = {
        **{k: v for k, v in os.environ.items() if k not in NAMES and not k.startswith("CONTROL_PLANE_")},
        "W2_TUNNEL_KEY": vals["OPEN_AI_TUNNEL_KEY"],
        "CONTROL_PLANE_TUNNEL_ID": vals["OPEN_AI_TUNNEL_ID"],
        "CONTROL_PLANE_ORGANIZATION_ID": vals["OPEN_AI_ORGANIZATION"],
    }
    args = [binary, sys.argv[1], "--control-plane.api-key", "env:W2_TUNNEL_KEY",
            "--mcp.server-url", f"http://127.0.0.1:{port}/mcp",
            "--health.listen-addr", os.environ.get("W2_HEALTH_ADDR", "127.0.0.1:8790")]
    if sys.argv[1] == "doctor":
        args.append("--explain")

    # Longest first so a value that contains another is replaced whole.
    redactions = sorted(((v, f"<{n}>") for n, v in vals.items()), key=lambda p: -len(p[0]))
    log = open(c._path("tunnel.log"), "a")
    os.chmod(log.name, 0o600)
    log.write(f"--- {c.now_iso()} tunnel-client {sys.argv[1]}\n")
    proc = subprocess.Popen(args, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, bufsize=1)
    try:
        for line in proc.stdout:
            for v, tag in redactions:
                line = line.replace(v, tag)
            line = SHAPES.sub("<redacted>", line)  # partial or masked forms
            sys.stdout.write(line)
            log.write(line)
            log.flush()
    except KeyboardInterrupt:
        proc.terminate()
    sys.exit(proc.wait())


if __name__ == "__main__":
    main()
