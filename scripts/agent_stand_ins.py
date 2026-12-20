"""Loopback services that let an agent be qualified without an account.

`ResponsesApi` is a stand-in OpenAI Responses API for Codex. It follows the few
instructions scripts/qualify-codex-queue.py types, so a turn takes the same
shape as with a real model and always the same one. Claude Code's stand-in is
`MockApi` in scripts/capture-vt.py.

`RefusingProxy` refuses every connection an agent tries to make elsewhere and
remembers where it was going.
"""
import http.server
import json
import re
import threading
import time

REPLY = re.compile(r"reply only (\w+)\.", re.IGNORECASE)
SLEEP = re.compile(r"\bsleep (\d+)\b")
ESCALATED = re.compile(r"require_escalated\s+to run (\w+)")
STILL_RUNNING = re.compile(r"session ID (\d+)")


def _text(item):
    content = item.get("content")
    if isinstance(content, str):
        return content
    return "\n".join(part.get("text") or "" for part in content or [] if isinstance(part, dict))


def _output(item):
    value = item.get("output")
    return value if isinstance(value, str) else json.dumps(value)


def next_step(request):
    """What a model that does as it is told does next: ("say", text) or
    ("call", tool name, arguments)."""
    instruction, outputs = None, []
    for item in request.get("input") or []:
        if item.get("role") == "user" and REPLY.search(_text(item)):
            instruction, outputs = _text(item), []
        elif str(item.get("type", "")).endswith("_call_output"):
            outputs.append(_output(item))
    if instruction is None:
        return "say", "ok"
    commands = []
    if SLEEP.search(instruction):
        commands.append((f"sleep {SLEEP.search(instruction)[1]}", False))
    if ESCALATED.search(instruction):
        commands.append((ESCALATED.search(instruction)[1], True))
    # A long command answers "still running" until it is polled again.
    running = outputs and STILL_RUNNING.search(outputs[-1])
    if running:
        return "call", "write_stdin", {"session_id": int(running[1]), "chars": "",
                                       "yield_time_ms": 30000}
    finished = sum(not STILL_RUNNING.search(output) for output in outputs)
    if finished >= len(commands):
        return "say", REPLY.search(instruction)[1]
    command, escalated = commands[finished]
    offered = {tool.get("name") for tool in request.get("tools") or []}
    if "exec_command" in offered or "shell_command" not in offered:
        name, arguments = "exec_command", {"cmd": command, "yield_time_ms": 30000}
    else:
        name, arguments = "shell_command", {"command": command, "timeout_ms": 60000}
    if escalated:
        arguments.update(sandbox_permissions="require_escalated",
                         justification="Check that Latch waits for an approval.")
    return "call", name, arguments


class _Server:
    def __init__(self, handler):
        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler)
        self.server.daemon_threads = True
        self.port = self.server.server_port
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    def close(self):
        self.server.shutdown()
        self.server.server_close()


class ResponsesApi(_Server):
    """A Responses API on 127.0.0.1. `config` is the Codex config that uses it."""

    def __init__(self):
        self.requests = 0
        api = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def log_message(self, *_):
                pass

            def do_GET(self):
                self.send_error(404)

            def do_POST(self):
                body = self.rfile.read(int(self.headers.get("content-length") or 0))
                try:
                    request = json.loads(body)
                except ValueError:
                    return self.send_error(400)
                if not self.path.endswith("/responses"):
                    return self.send_error(404)
                api.requests += 1
                try:
                    self.send_response(200)
                    self.send_header("content-type", "text/event-stream")
                    self.end_headers()
                    for event in api.events(request, f"{api.requests:04d}"):
                        self.wfile.write(
                            f"event: {event['type']}\ndata: {json.dumps(event)}\n\n".encode())
                        self.wfile.flush()
                        time.sleep(0.1)
                except OSError:
                    pass  # an interrupted turn hangs up

        super().__init__(Handler)
        self.config = (
            'model_provider = "latch_stand_in"\n'
            "[analytics]\nenabled = false\n"
            '[model_providers.latch_stand_in]\nname = "Latch stand-in"\n'
            f'base_url = "http://127.0.0.1:{self.port}/v1"\nwire_api = "responses"\n'
            "requires_openai_auth = false\n")

    @staticmethod
    def events(request, number):
        kind, *step = next_step(request)
        response = {"id": "resp_" + number, "object": "response", "status": "in_progress",
                    "model": request.get("model"), "output": []}
        yield {"type": "response.created", "response": response}
        if kind == "say":
            item = {"type": "message", "id": "msg_" + number, "role": "assistant",
                    "status": "in_progress", "content": []}
            yield {"type": "response.output_item.added", "output_index": 0, "item": item}
            yield {"type": "response.output_text.delta", "output_index": 0, "content_index": 0,
                   "item_id": item["id"], "delta": step[0]}
            item = dict(item, status="completed", content=[
                {"type": "output_text", "text": step[0], "annotations": []}])
        else:
            item = {"type": "function_call", "id": "fc_" + number, "call_id": "call_" + number,
                    "name": step[0], "arguments": json.dumps(step[1]), "status": "completed"}
            yield {"type": "response.output_item.added", "output_index": 0, "item": item}
        yield {"type": "response.output_item.done", "output_index": 0, "item": item}
        yield {"type": "response.completed", "response": dict(
            response, status="completed", output=[item],
            usage={"input_tokens": 40, "input_tokens_details": {"cached_tokens": 0},
                   "output_tokens": 10, "output_tokens_details": {"reasoning_tokens": 0},
                   "total_tokens": 50})}


class RefusingProxy(_Server):
    """An HTTP proxy that refuses everything. `env` points a process at it."""

    def __init__(self):
        self.refused = set()
        proxy = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def log_message(self, *_):
                pass

            def refuse(self):
                # A host and port only: a path or query could hold anything.
                target = re.sub(r"^\w+://", "", self.path).split("/")[0]
                proxy.refused.add(target[:200])
                self.close_connection = True
                try:
                    self.send_error(403, "qualification runs offline")
                except OSError:
                    pass

            do_CONNECT = do_GET = do_HEAD = do_POST = do_PUT = do_DELETE = refuse

        super().__init__(Handler)
        address = f"http://127.0.0.1:{self.port}"
        local = "127.0.0.1,localhost,::1"
        self.env = {"HTTP_PROXY": address, "HTTPS_PROXY": address, "ALL_PROXY": address,
                    "http_proxy": address, "https_proxy": address, "all_proxy": address,
                    "NO_PROXY": local, "no_proxy": local}
