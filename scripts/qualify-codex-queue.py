#!/usr/bin/env python3
"""Live qualification of Latch's Codex host queue against one Codex binary.

Each scenario runs a real Codex terminal and app-server through Latch's loopback
conversation gateway, with its own Latch home, Codex home and empty directory,
and judges the event order the queue depends on. It uses your Codex sign-in and
makes real model requests. See docs/CODEX_QUEUE_QUALIFICATION.md.

    scripts/qualify-codex-queue.py /path/to/codex [--report report.json]
    scripts/qualify-codex-queue.py --self-test

Exit status: 0 every case passed, 1 a case failed, 2 the check could not run.
"""
import argparse
import base64
import datetime
import fcntl
import json
import os
import pathlib
import pty
import secrets
import select
import shlex
import shutil
import socket
import struct
import subprocess
import sys
import tempfile
import termios
import threading
import time
import urllib.request

REPO = pathlib.Path(__file__).resolve().parent.parent
VERSIONS = REPO / "crates/latch/src/observer/codex/qualified-versions.txt"
UNQUALIFIED = "codex-cli 0.0.0-unqualified"
WAIT = 120


class Failure(Exception):
    """The queue did not behave as required."""


def require(condition, message):
    if not condition:
        raise Failure(message)


def qualified_versions():
    lines = (line.strip() for line in VERSIONS.read_text().splitlines())
    return [line for line in lines if line and not line.startswith("#")]


# Judgements. Each reads the session's activity journal and nothing else, so the
# self-test can hand it an order that must fail. Two writers share the journal:
# the queue owner and the app-server observer. Positions are compared only
# between records from the same writer.


def user_rows(journal):
    """(position, turn, item id, text) of every user message Codex recorded."""
    rows = []
    for position, record in enumerate(journal):
        params = record.get("params") or {}
        item = params.get("item") or {}
        if record.get("method") == "item/completed" and item.get("type") == "userMessage":
            rows.append((position, params.get("turnId"), item.get("id"),
                         json.dumps(item.get("content"))))
    return rows


def rows_with(journal, marker):
    return [row for row in user_rows(journal) if marker in row[3]]


def turn_position(journal, method, turn):
    for position, record in enumerate(journal):
        if record.get("method") == method and \
                ((record.get("params") or {}).get("turn") or {}).get("id") == turn:
            return position
    return None


def deliveries(journal, item):
    """Queue states of one item in order, and the source row if delivered."""
    names, source = [], None
    for record in journal:
        params = record.get("params") or {}
        if record.get("method") != "latch/codex/queue" or params.get("itemId") != item:
            continue
        value = params.get("delivery")
        if isinstance(value, dict):
            name = next(iter(value))
            if name == "Delivered":
                source = value[name]["source_item_id"]
        else:
            name = value
        names.append(name)
    return names, source


def check_fresh_turns(journal, running_turn, queued):
    """Each (item, marker), in order, became the only input of its own new turn,
    after the turn before it had completed."""
    previous, used = running_turn, {running_turn}
    for item, marker in queued:
        names, source = deliveries(journal, item)
        require(names == ["Held", "HandoffPending", "Delivered"],
                f"{marker}: queue states were {names}")
        found = [row for row in user_rows(journal) if row[2] == source]
        require(len(found) == 1, f"{marker}: {len(found)} user rows carry its source id")
        position, turn, _, text = found[0]
        require(marker in text, f"{marker}: delivered source row has other text")
        require(turn not in used, f"{marker}: joined an earlier turn instead of a new one")
        require(sum(row[1] == turn for row in user_rows(journal)) == 1,
                f"{marker}: was not the only input of its turn")
        completed = turn_position(journal, "turn/completed", previous)
        require(completed is not None and completed < position,
                f"{marker}: recorded before the previous turn completed")
        started = turn_position(journal, "turn/started", turn)
        require(started is None or completed < started,
                f"{marker}: its turn started before the previous turn completed")
        used.add(turn)
        previous = turn
    for marker in {marker for _, marker in queued}:
        expected = sum(marker == other for _, other in queued)
        require(len(rows_with(journal, marker)) == expected,
                f"{marker}: provider input count differs from {expected}")


def check_absent(journal, marker):
    require(not rows_with(journal, marker), f"{marker}: reached the provider")


def check_held(journal, item, marker):
    names, _ = deliveries(journal, item)
    require(names == ["Held"], f"{marker}: released while a request was open: {names}")
    check_absent(journal, marker)


def check_steered(journal, item, turn, marker):
    names, _ = deliveries(journal, item)
    require(names[:2] == ["Held", "HandoffPending"] and "Refused" not in names,
            f"{marker}: queue states were {names}")
    require([row[1] for row in rows_with(journal, marker)] == [turn],
            f"{marker}: did not appear exactly once in the steered turn")


def check_terminal_race(journal, running_turn, item, queued, typed):
    """The queued message keeps its own new turn ahead of terminal input."""
    mine, theirs = rows_with(journal, queued), rows_with(journal, typed)
    require(len(mine) == 1 and len(theirs) == 1,
            f"expected one row each, saw {len(mine)} queued and {len(theirs)} typed")
    names, _ = deliveries(journal, item)
    require("HandoffPending" in names and "Refused" not in names,
            f"queue states were {names}")
    require(mine[0][1] != running_turn, "queued message joined the running turn")
    completed = turn_position(journal, "turn/completed", running_turn)
    require(completed is not None and completed < mine[0][0],
            "queued message was recorded before the running turn completed")
    require(mine[0][0] < theirs[0][0], "terminal input overtook the queued message")


# Live host.


class WebSocket:
    """The little of RFC 6455 the conversation gateway needs."""

    def __init__(self, host, port, path, headers):
        self.sock = socket.create_connection((host, port), timeout=10)
        key = base64.b64encode(os.urandom(16)).decode()
        lines = [f"GET {path} HTTP/1.1", f"Host: {host}:{port}", "Upgrade: websocket",
                 "Connection: Upgrade", f"Sec-WebSocket-Key: {key}",
                 "Sec-WebSocket-Version: 13"] + [f"{k}: {v}" for k, v in headers.items()]
        self.sock.sendall(("\r\n".join(lines) + "\r\n\r\n").encode())
        self.buffer = b""
        while b"\r\n\r\n" not in self.buffer:
            self._fill()
        head, self.buffer = self.buffer.split(b"\r\n\r\n", 1)
        require(b" 101 " in head.split(b"\r\n")[0], "gateway refused the websocket")
        self.message = b""

    def _fill(self):
        chunk = self.sock.recv(65536)
        if not chunk:
            raise Failure("gateway closed the conversation")
        self.buffer += chunk

    def _take(self, count):
        while len(self.buffer) < count:
            self._fill()
        data, self.buffer = self.buffer[:count], self.buffer[count:]
        return data

    def send(self, payload, opcode=1):
        mask = os.urandom(4)
        size = len(payload)
        if size < 126:
            head = bytes([0x80 | opcode, 0x80 | size])
        elif size < 65536:
            head = bytes([0x80 | opcode, 0x80 | 126]) + struct.pack(">H", size)
        else:
            head = bytes([0x80 | opcode, 0x80 | 127]) + struct.pack(">Q", size)
        self.sock.sendall(head + mask + bytes(b ^ mask[i % 4] for i, b in enumerate(payload)))

    def receive(self, timeout):
        """The next JSON message, or None if nothing arrives in time."""
        if not self.buffer and not select.select([self.sock], [], [], timeout)[0]:
            return None
        while True:
            first, second = self._take(2)
            size = second & 0x7F
            if size == 126:
                size = struct.unpack(">H", self._take(2))[0]
            elif size == 127:
                size = struct.unpack(">Q", self._take(8))[0]
            data, opcode = self._take(size), first & 0x0F
            if opcode == 8:
                raise Failure("gateway closed the conversation")
            if opcode == 9:
                self.send(data, 10)
            elif opcode in (0, 1):
                self.message += data
                if first & 0x80:
                    message, self.message = self.message, b""
                    return json.loads(message)


class Client:
    """One phone's view of the conversation, with an Interact grant."""

    def __init__(self, host):
        address, port = host.gateway_address
        self.socket = WebSocket(address, port, f"/v2/sessions/{host.session.name}/conversation",
                                {"Authorization": "Bearer " + host.token,
                                 "X-Latch-Device-Grant": "interact"})
        self.state, self.epoch, self.items = {}, None, {}
        self.snapshot = self.wait(lambda frame: frame["type"] == "snapshot", "a snapshot")

    def wait(self, matches, label, timeout=WAIT):
        end = time.monotonic() + timeout
        while time.monotonic() < end:
            frame = self.socket.receive(0.2)
            if frame is None:
                continue
            if frame.get("type") == "snapshot":
                self.epoch = frame.get("operationEpoch")
            self.state = frame.get("state") or self.state
            for item in frame.get("items") or []:
                self.items[item["id"]] = item
            if matches(frame):
                return frame
        raise Failure("timed out waiting for " + label)

    def wait_state(self, matches, label):
        if not matches(self.state):
            self.wait(lambda _: matches(self.state), label)
        return self.state

    def operation(self, name, kind="send_message", **payload):
        self.socket.send(json.dumps(dict(
            type=kind, operationEpoch=self.epoch, operationId=name, **payload)).encode())
        return self.wait(lambda frame: frame.get("operationId") == name, "the result of " + name)

    def queue(self, name, text):
        receipt = self.operation(name, text=text)
        require(receipt.get("status") == "queued" and receipt.get("itemId"),
                f"busy send was not queued: {receipt.get('status')} {receipt.get('reason', '')}")
        return receipt["itemId"]

    def close(self):
        self.socket.sock.close()


def quiet(text):
    return f"Reply only {text}. Do not use any tools."


def slow(seconds, reply):
    return f"Run the shell command sleep {seconds} immediately, then reply only {reply}."


class Host:
    """An isolated Latch session running Codex, its terminal and a gateway."""

    def __init__(self, options, claimed, config="", args=()):
        self.options, self.claimed, self.config = options, claimed, config
        self.args = args

    def __enter__(self):
        self.ui = self.gateway = self.session = self.master = self.short = None
        self.output = bytearray()
        self.root = pathlib.Path(os.path.realpath(
            tempfile.mkdtemp(prefix="codex-queue-", dir=self.options.work_dir)))
        try:
            self.start()
        except BaseException:
            self.__exit__()
            raise
        return self

    def start(self):
        root = self.root
        # Unix socket paths are limited to about 100 bytes.
        self.short = pathlib.Path("/tmp/lcq-" + secrets.token_hex(4))
        self.short.symlink_to(root, target_is_directory=True)
        codex_home, self.cwd, shim_dir = root / "codex", root / "sandbox", root / "bin"
        for directory in (codex_home, self.cwd, shim_dir):
            directory.mkdir(mode=0o700)
        source = pathlib.Path(os.environ.get("CODEX_HOME") or pathlib.Path.home() / ".codex")
        if (source / "auth.json").is_file():
            shutil.copyfile(source / "auth.json", codex_home / "auth.json")
            (codex_home / "auth.json").chmod(0o600)
        (codex_home / "config.toml").write_text(
            "check_for_update_on_startup = false\n" + self.config +
            f'[projects."{self.cwd}"]\ntrust_level = "trusted"\n')
        # Latch queues only for listed versions, so the candidate reports a
        # listed one here. Everything else runs the candidate unchanged.
        shim = shim_dir / "codex"
        shim.write_text(
            '#!/bin/sh\nif [ "$#" -eq 1 ] && [ "$1" = --version ]; then\n'
            f"  echo {shlex.quote(self.claimed)}\n  exit 0\nfi\n"
            'if [ "$1" = app-server ]; then exec 2>"$CODEX_HOME/server.stderr"; fi\n'
            f'exec {shlex.quote(str(self.options.codex))} "$@"\n')
        shim.chmod(0o700)
        keep = ("HOME", "USER", "LOGNAME", "SHELL", "LANG", "LC_ALL", "TMPDIR", "OPENAI_API_KEY")
        self.env = {key: os.environ[key] for key in keep if key in os.environ}
        self.env.update(PATH=f"{shim_dir}:{os.environ['PATH']}", TERM="xterm-256color",
                        CODEX_HOME=str(codex_home), LATCH_HOME=str(self.short / "host"),
                        LATCHD_SOCKET_DIR=str(self.short / "sock"))
        self.master, slave = pty.openpty()
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 38, 110, 0, 0))
        self.ui = subprocess.Popen(
            [str(self.options.latch), "run", "--name", "codex-queue-check", "--", str(shim),
             *self.args],
            stdin=slave, stdout=slave, stderr=slave, cwd=self.cwd, env=self.env,
            start_new_session=True)
        os.close(slave)
        threading.Thread(target=self.drain, args=(self.master,), daemon=True).start()
        self.session = self.until(
            lambda: next(iter((root / "host/sessions").glob("ses_*")), None), "a session", 30)
        self.token = secrets.token_urlsafe(34)
        token_file, ready = root / "token", root / "ready"
        token_file.write_text(self.token + "\n")
        token_file.chmod(0o600)
        self.gateway = subprocess.Popen(
            [str(self.options.latch), "serve", "--bind", "127.0.0.1:0", "--ready-file",
             str(ready), "--token-file", str(token_file)],
            env=self.env, cwd=self.cwd, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

        def address():
            try:
                value = json.loads(ready.read_text())
            except (OSError, ValueError):
                return None
            url = value.get("gatewayUrl") or value.get("url") or value["bind"]
            host, port = url.split("://")[-1].rstrip("/").rsplit(":", 1)
            return host, int(port)

        self.gateway_address = self.until(address, "the gateway", 30)
        self.until(lambda: b"Codex" in self.output, "the Codex terminal", 60)
        time.sleep(1)

    def drain(self, master):
        while True:
            try:
                data = os.read(master, 65536)
            except OSError:
                return
            if not data:
                return
            self.output.extend(data)

    def __exit__(self, *_):
        if self.session is not None:
            self.stop()
        for process in (self.ui, self.gateway):
            if process is not None and process.poll() is None:
                process.terminate()
                try:
                    process.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    process.kill()
        if self.short is not None:
            self.short.unlink(missing_ok=True)
        (self.root / "codex/auth.json").unlink(missing_ok=True)
        if self.options.keep:
            print("kept " + str(self.root), file=sys.stderr)
        else:
            shutil.rmtree(self.root, ignore_errors=True)

    def stop(self):
        subprocess.run([str(self.options.latch), "stop", self.session.name], env=self.env,
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=20)

    def until(self, ready, label, timeout=WAIT):
        end = time.monotonic() + timeout
        while time.monotonic() < end:
            value = ready()
            if value:
                return value
            time.sleep(0.05)
        raise Failure("timed out waiting for " + label)

    def keys(self, text):
        os.write(self.master, text.encode())
        time.sleep(0.3)

    def prompt(self, text):
        self.keys("\x1b[200~" + text + "\x1b[201~")
        self.keys("\r")

    def journal(self):
        path = self.session / "codex-activity.jsonl"
        records = []
        if path.exists():
            for line in path.read_text(errors="replace").splitlines():
                try:
                    records.append(json.loads(line))
                except ValueError:
                    pass  # still being written, or a non-record line
        return [record for record in records if isinstance(record, dict)]

    def seen(self, kind, field="type"):
        return [record["params"] for record in self.journal()
                if record.get("method") == kind[0]
                and (record["params"].get("item") or {}).get(field) == kind[1]]

    def commands(self):
        return len(self.seen(("item/started", "commandExecution")))

    def completed_turns(self):
        return sum(r.get("method") == "turn/completed" for r in self.journal())

    def replied(self, text):
        return any(p["item"].get("text", "").strip() == text
                   for p in self.seen(("item/completed", "agentMessage")))

    def run_tool(self, seconds, reply):
        """Starts a slow turn from the terminal; returns once its tool runs."""
        before = self.commands()
        self.prompt(slow(seconds, reply))
        self.until(lambda: self.commands() > before, "the running tool")

    def queueing_client(self):
        client = Client(self)
        client.wait_state(lambda s: s.get("hostQueueTiming") == "afterTurn" and s.get("steerTurnId"),
                          "the host queue to be offered")
        return client


# Scenarios. Each calls passed(case) as soon as that case is proven.


def launch_config(options, version):
    """Compare the first effective turn with intentionally different home defaults."""
    marker = "LATCH_ORIENTATION_" + secrets.token_hex(8)
    config = ('model_reasoning_effort = "high"\napproval_policy = "on-request"\n'
              'sandbox_mode = "workspace-write"\n')
    args = ["-c", f'developer_instructions="{marker}"', "--config", 'model_reasoning_effort="low"',
            "-m", options.launch_config, "-a", "never", "-s", "read-only"]
    with Host(options, version, config, args) as host:
        host.prompt(quiet("CHECK_LAUNCH"))
        host.until(host.completed_turns, "the hosted turn to complete")
        require(host.replied("CHECK_LAUNCH"), "no successful response")
        home = host.root / "codex"
        records = [json.loads(line) for path in home.glob("sessions/**/rollout-*.jsonl")
                   for line in path.read_text().splitlines()]
        require(any(row["type"] == "response_item" and row["payload"].get("role") == "developer"
                    and marker in json.dumps(row["payload"]) for row in records),
                "orientation missing from developer messages")
        turn = next((row["payload"] for row in records if row["type"] == "turn_context"), {})
        for key, expected in (("model", options.launch_config), ("effort", "low"),
                              ("approval_policy", "never")):
            require(turn.get(key) == expected, f"unexpected {key} in turn context")
        require(turn.get("sandbox_policy", {}).get("type") == "read-only", "unexpected sandbox")
        for stream in (host.output, (home / "server.stderr").read_bytes()):
            require(b"deprecat" not in stream.lower(), "deprecation warning at launch")
        # An unknown field inside a valid table must fail before server startup.
        refused = subprocess.run(
            [options.latch, "__codex-session", host.root, "--", options.codex,
             "--config", "tui={latch_unknown_field=true}"],
            cwd=host.cwd, env=host.env, capture_output=True, timeout=15)
        require(refused.returncode != 0 and b"latch_unknown_field" in refused.stderr
                and b"config.toml" in refused.stderr and not (host.root / "codex.sock").exists(),
                "unknown nested override was not clearly refused")


def idle_send(options, passed):
    with Host(options, options.claimed) as host:
        host.prompt(quiet("CHECK_WARMUP"))
        host.until(lambda: host.replied("CHECK_WARMUP"), "the first reply")
        host.until(lambda: host.completed_turns() >= 1, "the first turn to complete")
        client = Client(host)
        client.wait_state(lambda s: (s.get("sendMessage") or {}).get("enabled"), "an idle agent")
        receipt = client.operation("idle", text=quiet("CHECK_IDLE"))
        require(receipt.get("status") in ("accepted", "queued"),
                f"idle send was {receipt.get('status')}")
        host.until(lambda: host.replied("CHECK_IDLE"), "the reply to the idle send")
        require(len(rows_with(host.journal(), "CHECK_IDLE")) == 1, "idle send was not recorded once")
        client.close()
        passed("idle_send")


def busy_queue(options, passed):
    with Host(options, options.claimed) as host:
        host.run_tool(20, "CHECK_FIRST")
        client = host.queueing_client()
        running = client.state["steerTurnId"]
        first = client.queue("a", quiet("CHECK_DUP"))
        second = client.queue("b", quiet("CHECK_DUP"))
        gone = client.queue("delete", quiet("CHECK_WITHDRAWN"))
        require(len({first, second, gone}) == 3, "queued items share an id")
        removed = client.operation("withdraw", "withdraw_message", itemId=gone)
        require(removed.get("status") == "accepted", f"withdraw was {removed.get('status')}")
        client.close()
        host.keys("CHECK_DRAFT")
        host.until(lambda: host.completed_turns() >= 3, "both queued turns", WAIT * 2)
        host.until(lambda: deliveries(host.journal(), second)[1], "the second delivery")
        journal = host.journal()
        check_fresh_turns(journal, running, [(first, "CHECK_DUP"), (second, "CHECK_DUP")])
        passed("busy_fifo")
        check_absent(journal, "CHECK_WITHDRAWN")
        require(deliveries(journal, gone)[0] == ["Held", "Withdrawn"], "withdrawn item moved again")
        passed("withdraw")
        host_address, port = host.gateway_address
        request = urllib.request.Request(
            f"http://{host_address}:{port}/v2/sessions/{host.session.name}/preview",
            headers={"Authorization": "Bearer " + host.token})
        with urllib.request.urlopen(request, timeout=15) as response:
            require(b"CHECK_DRAFT" in response.read(), "unsent terminal draft was lost")
        passed("draft_preserved")


def steer(options, passed):
    with Host(options, options.claimed) as host:
        host.run_tool(8, "CHECK_EARLIER")
        host.until(lambda: host.completed_turns() >= 1, "the earlier turn")
        earlier = host.seen(("item/started", "commandExecution"))[0]["turnId"]
        host.run_tool(20, "CHECK_ORIGINAL")
        client = host.queueing_client()
        client.wait_state(lambda s: s.get("steerTurnId") not in (None, earlier), "the new turn")
        active = client.state["steerTurnId"]
        item = client.queue("held", quiet("CHECK_STEER"))
        stale = client.operation("stale", "steer_message", expectedTurnId=earlier,
                                 text="ignored", queuedItemId=item)
        require(stale.get("status") == "refused", f"stale steer was {stale.get('status')}")
        valid = client.operation("steer", "steer_message", expectedTurnId=active,
                                 text="CHECK_MUTATED", queuedItemId=item)
        require(valid.get("status") == "accepted", f"steer was {valid.get('status')}")
        host.until(lambda: turn_position(host.journal(), "turn/completed", active) is not None,
                   "the steered turn")
        check_steered(host.journal(), item, active, "CHECK_STEER")
        check_absent(host.journal(), "CHECK_MUTATED")
        client.close()
        passed("steer")


def open_request(options, passed):
    config = 'approval_policy = "on-request"\nsandbox_mode = "workspace-write"\n'
    with Host(options, options.claimed, config) as host:
        host.prompt("Run sleep 12, then use exec_command with sandbox_permissions "
                    "require_escalated to run pwd for this test. Wait for approval. "
                    "Then reply only CHECK_APPROVED.")
        host.until(host.commands, "the running tool")
        client = host.queueing_client()
        running = client.state["steerTurnId"]
        item = client.queue("held", quiet("CHECK_HELD"))
        client.wait_state(lambda s: s.get("pendingRequest"), "the approval request")
        time.sleep(3)
        check_held(host.journal(), item, "CHECK_HELD")
        host.keys("y")
        host.keys("\r")
        host.until(lambda: deliveries(host.journal(), item)[1], "delivery after approval", WAIT * 2)
        host.until(lambda: rows_with(host.journal(), "CHECK_HELD"), "the queued input")
        check_fresh_turns(host.journal(), running, [(item, "CHECK_HELD")])
        client.close()
        passed("open_request")


def terminal_input(options, passed):
    with Host(options, options.claimed) as host:
        host.run_tool(10, "CHECK_INITIAL")
        client = host.queueing_client()
        running = client.state["steerTurnId"]
        item = client.queue("race", slow(12, "CHECK_QUEUED"))
        host.until(lambda: "HandoffPending" in deliveries(host.journal(), item)[0], "the handoff")
        host.prompt(quiet("CHECK_TYPED"))
        host.until(lambda: rows_with(host.journal(), "CHECK_TYPED")
                   and rows_with(host.journal(), "CHECK_QUEUED"), "both inputs")
        check_terminal_race(host.journal(), running, item, "CHECK_QUEUED", "CHECK_TYPED")
        client.close()
        passed("terminal_input")


def interrupt_and_loss(options, passed):
    with Host(options, options.claimed) as host:
        host.run_tool(30, "CHECK_STOPPED")
        client = host.queueing_client()
        running = client.state["steerTurnId"]
        item = client.queue("interrupted", quiet("CHECK_AFTER_STOP"))
        host.keys("\x1b")
        host.until(lambda: host.replied("CHECK_AFTER_STOP"), "the reply after interrupting")
        host.until(lambda: deliveries(host.journal(), item)[1], "the delivery record")
        check_fresh_turns(host.journal(), running, [(item, "CHECK_AFTER_STOP")])
        passed("interrupted_turn")
        client.close()
        host.run_tool(30, "CHECK_LAST")
        client = host.queueing_client()
        lost = client.queue("lost", quiet("CHECK_LOST"))
        client.close()
        host.stop()
        time.sleep(3)
        client = Client(host)
        refused = lambda: "refused" in json.dumps(client.items.get(lost, {})).lower()
        if not refused():
            client.wait(lambda _: refused(), "the held message to be refused")
        require("CHECK_LOST" in json.dumps(client.items[lost]), "refused message lost its text")
        check_absent(host.journal(), "CHECK_LOST")
        client.close()
        passed("owner_loss")


def unqualified_control(options, passed):
    with Host(options, UNQUALIFIED) as host:
        host.run_tool(20, "CHECK_DIRECT")
        client = Client(host)
        client.wait_state(lambda s: s.get("phase") == "working", "a busy agent")
        require(not client.state.get("hostQueueTiming"), "an unqualified version offered a queue")
        require(not (client.state.get("sendMessage") or {}).get("enabled"), "busy send was offered")
        receipt = client.operation("off", text=quiet("CHECK_OFF"))
        require(receipt.get("status") == "refused", f"busy send was {receipt.get('status')}")
        time.sleep(5)
        require(b"CHECK_OFF" not in host.output, "refused text reached the terminal")
        check_absent(host.journal(), "CHECK_OFF")
        doctor = subprocess.run([str(options.latch), "doctor", "--json"], env=host.env,
                                capture_output=True, text=True, timeout=30)
        findings = json.loads(doctor.stdout)["findings"]
        require(any(f["code"] == "codex_queue_unqualified" and UNQUALIFIED in f["message"]
                    for f in findings), "latch doctor did not report the disabled queue")
        client.close()
        passed("unqualified_control")


# The first scenario also proves the environment works.
SCENARIOS = [
    (idle_send, ["idle_send"]),
    (busy_queue, ["busy_fifo", "withdraw", "draft_preserved"]),
    (steer, ["steer"]),
    (open_request, ["open_request"]),
    (terminal_input, ["terminal_input"]),
    (interrupt_and_loss, ["interrupted_turn", "owner_loss"]),
    (unqualified_control, ["unqualified_control"]),
]


def run_scenarios(options, scenarios):
    cases, result = [], None
    for index, (scenario, names) in enumerate(scenarios):
        done = []

        def passed(name, done=done):
            done.append(name)
            cases.append({"case": name, "result": "pass"})
            print("pass  " + name, flush=True)

        if result == "error":
            cases.extend({"case": name, "result": "skip"} for name in names)
            continue
        try:
            scenario(options, passed)
            require(done == names, f"cases not judged: {sorted(set(names) - set(done))}")
        except Exception as error:  # every case must end with a recorded result
            detail = str(error) if isinstance(error, Failure) else f"{type(error).__name__}: {error}"
            detail = detail.replace(str(pathlib.Path.home()), "~")[:400]
            for name in [name for name in names if name not in done]:
                cases.append({"case": name, "result": "fail", "detail": detail})
                print(f"FAIL  {name}: {detail}", flush=True)
            # Without one working round trip nothing says anything about the queue.
            if index == 0:
                result = "error"
    if result is None:
        result = "pass" if all(case["result"] == "pass" for case in cases) else "fail"
    return result, cases


def exit_status(result):
    return {"pass": 0, "fail": 1}.get(result, 2)


# Self-test: the judgements against orders that must and must not pass.


def synthetic(order):
    """A journal from short event names, as the two writers would record them."""
    journal = []
    for event in order.split():
        kind, _, rest = event.partition(":")
        if kind in ("started", "completed"):
            journal.append({"method": "turn/" + kind, "params": {"turn": {"id": rest}}})
        elif kind == "user":
            turn, source, text = rest.split(",")
            journal.append({"method": "item/completed", "params": {"turnId": turn, "item": {
                "type": "userMessage", "id": source, "content": text}}})
        else:
            item, _, source = rest.partition(",")
            delivery = {"Delivered": {"source_item_id": source}} if source else kind
            journal.append({"method": "latch/codex/queue",
                            "params": {"itemId": item, "delivery": delivery}})
    return journal


def self_test():
    queued = [("a", "ONE"), ("b", "TWO")]
    good = ("Held:a Held:b completed:t1 HandoffPending:a started:t2 user:t2,s2,ONE "
            "Delivered:a,s2 completed:t2 HandoffPending:b started:t3 user:t3,s3,TWO "
            "Delivered:b,s3 completed:t3")
    check_fresh_turns(synthetic(good), "t1", queued)
    broken = {
        "folded into the running turn":
            "Held:a Held:b HandoffPending:a user:t1,s2,ONE Delivered:a,s2 completed:t1 "
            "HandoffPending:b started:t3 user:t3,s3,TWO Delivered:b,s3",
        "released before the turn completed":
            "Held:a Held:b HandoffPending:a started:t2 user:t2,s2,ONE Delivered:a,s2 "
            "completed:t1 completed:t2 HandoffPending:b started:t3 user:t3,s3,TWO Delivered:b,s3",
        "second item overtook the first":
            "Held:a Held:b completed:t1 HandoffPending:b started:t2 user:t2,s2,TWO "
            "Delivered:b,s2 completed:t2 HandoffPending:a started:t3 user:t3,s3,ONE Delivered:a,s3",
        "delivered twice": good + " started:t4 user:t4,s4,ONE",
    }
    options = argparse.Namespace()
    for name, order in broken.items():
        def scenario(_, passed, order=order):
            check_fresh_turns(synthetic(order), "t1", queued)
            passed("busy_fifo")

        print(f"simulated: {name}")
        result, cases = run_scenarios(
            options, [(lambda _, passed: passed("idle_send"), ["idle_send"]),
                      (scenario, ["busy_fifo"])])
        assert result == "fail" and exit_status(result) == 1, name
        assert cases[1]["result"] == "fail", name

    def unusable(_, passed):
        raise Failure("no sign-in")

    print("simulated: Codex cannot complete a turn")
    result, cases = run_scenarios(
        options, [(unusable, ["idle_send"]), (unusable, ["busy_fifo"])])
    assert result == "error" and exit_status(result) == 2
    assert cases[1]["result"] == "skip"
    assert qualified_versions(), "the version list is empty"
    print("self-test passed")


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("codex", nargs="?", help="the Codex binary to qualify")
    parser.add_argument("--latch", default=str(REPO / "target/debug/latch"),
                        help="Latch build to test, with latchd beside it (default: %(default)s)")
    parser.add_argument("--report", help="write the JSON result here")
    parser.add_argument("--work-dir", help="where the isolated homes are created")
    parser.add_argument("--keep", action="store_true", help="keep the isolated homes")
    parser.add_argument("--launch-config", metavar="MODEL",
                        help="only check launch settings with a qualified release and low-effort model")
    parser.add_argument("--self-test", action="store_true",
                        help="check that wrong event orders fail; no Codex needed")
    options = parser.parse_args()
    if options.self_test:
        self_test()
        return 0
    found = options.codex and shutil.which(options.codex)
    if not found or not os.access(options.latch, os.X_OK):
        parser.error("give an executable Codex binary, and build Latch first "
                     "(cargo build -p latch -p latchd)")
    options.codex = pathlib.Path(os.path.abspath(found))
    options.latch = pathlib.Path(options.latch).resolve()
    if options.work_dir:
        os.makedirs(options.work_dir, exist_ok=True)
    version = subprocess.run([str(options.codex), "--version"], capture_output=True,
                             text=True, timeout=30, check=True).stdout.strip()
    if options.launch_config:
        if version not in qualified_versions() or options.report:
            parser.error("--launch-config needs a qualified version and produces no queue report")
        try:
            launch_config(options, version)
        except Failure as error:
            print(f"FAIL  {version} launch config: {error}", file=sys.stderr)
            return 1
        print(f"PASS  {version} launch config")
        return 0
    options.claimed = qualified_versions()[-1]
    started = datetime.datetime.now(datetime.timezone.utc).isoformat(timespec="seconds")
    revision = subprocess.run(["git", "-C", str(REPO), "describe", "--always", "--dirty"],
                              capture_output=True, text=True).stdout.strip()
    print(f"qualifying {version}", flush=True)
    result, cases = run_scenarios(options, SCENARIOS)
    print(f"{result.upper()}  {version}")
    if options.report:
        pathlib.Path(options.report).write_text(json.dumps(
            {"codexVersion": version, "result": result, "latchRevision": revision,
             "startedAt": started, "platform": sys.platform, "cases": cases}, indent=2) + "\n")
    return exit_status(result)


if __name__ == "__main__":
    sys.exit(main())
