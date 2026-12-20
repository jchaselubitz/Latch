#!/usr/bin/env python3
"""Qualifies one Codex or Claude Code release for Latch, on macOS.

    just qualify codex 0.180.0
    just qualify claude 2.1.360

Uses the installed agent if it has that version, otherwise downloads it from npm
into a scratch folder. Nothing else needs the network and no account is used.

  codex   the host queue cases and the launch settings check
          (scripts/qualify-codex-queue.py --stand-in)
  claude  re-records the watchdog and prompt screens (scripts/capture-vt.py),
          runs the rule suites on them, and checks a launch hosted by Latch

Writes result.json, summary.md and, on a pass that changes something,
change.patch to target/agent-qualification/<agent>-<version>/. It never edits
tracked files, commits or pushes. See docs/AGENT_QUALIFICATION.md.

Exit status: 0 pass, 1 a case failed, 2 the check could not run.
"""
import argparse
import concurrent.futures
import datetime
import difflib
import fcntl
import importlib.util
import json
import os
import pathlib
import pty
import re
import shlex
import shutil
import signal
import struct
import subprocess
import sys
import tempfile
import termios
import threading
import time

from agent_stand_ins import RefusingProxy, next_step

REPO = pathlib.Path(__file__).resolve().parent.parent
QUEUE_SCRIPT = REPO / "scripts/qualify-codex-queue.py"
CAPTURE_SCRIPT = REPO / "scripts/capture-vt.py"
CODEX_VERSIONS = "crates/latch/src/observer/codex/qualified-versions.txt"
CODEX_RECORDS = "planning/codex-qualification"
CLAUDE_RECORDS = "planning/claude-qualification"
COVERAGE = "docs/WATCHDOG_COVERAGE.md"
VT = "fixtures/vt"
COMPOSER = "fixtures/conversation/claude/composer"
NATIVE = {"codex": ("@openai/codex", "node_modules/@openai/codex*/vendor/*/**/codex"),
          "claude": ("@anthropic-ai/claude-code",
                     "node_modules/@anthropic-ai/claude-code-darwin-*/claude")}
# A recording is timed, so a busy Mac can cut one short. A prompt the agent
# really changed fails every time.
RECORDINGS = 3
DIFF_LINES = 60


class CouldNotRun(Exception):
    """Nothing was learned about the release."""


def load(path):
    spec = importlib.util.spec_from_file_location(path.stem.replace("-", "_"), path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class Run:
    """One qualification: its scratch folder, time limit and child processes."""

    def __init__(self, options):
        self.options = options
        self.deadline = time.monotonic() + options.minutes * 60
        self.out = pathlib.Path(options.out).resolve()
        if self.out.exists():
            if any(self.out.iterdir()) and not (self.out / "result.json").is_file() \
                    and not (self.out / "logs").is_dir():
                sys.exit(f"{self.out} is not an earlier result; give another --out")
            shutil.rmtree(self.out)
        (self.out / "logs").mkdir(parents=True)
        # Short, because Unix socket paths are limited to about 100 bytes.
        self.scratch = pathlib.Path(os.path.realpath(tempfile.mkdtemp(prefix="lq-", dir="/tmp")))
        self.proxy = RefusingProxy()

    def command(self, name, *command, env=None, cwd=REPO, check=True):
        """Runs a child within the time limit; returns (status, output)."""
        log = self.out / "logs" / f"{name}.log"
        with log.open("w") as output:
            child = subprocess.Popen([str(part) for part in command], cwd=cwd, stdout=output,
                                     stderr=subprocess.STDOUT, stdin=subprocess.DEVNULL,
                                     env={**os.environ, **(env or {})}, start_new_session=True)
            try:
                # In short waits, because `stop` moves the deadline.
                while child.poll() is None:
                    if time.monotonic() > self.deadline:
                        raise CouldNotRun(f"{name} was still running at the time limit of "
                                          f"{self.options.minutes} minutes")
                    time.sleep(0.1)
            finally:
                if child.poll() is None:
                    stop_group(child)
        text = log.read_text(errors="replace")
        if check and child.returncode:
            raise CouldNotRun(f"{name} failed: {text.strip()[-1200:]}")
        return child.returncode, text

    def stop(self, *_):
        """A signal handler: ends the run early, with the usual cleanup."""
        self.deadline = 0
        sys.exit(2)

    def close(self):
        """Stops whatever this run started and removes its scratch folder."""
        # Latch and the agents all run from the scratch folder, so its path picks
        # out this run's processes, including daemons that left their group.
        for sign in (signal.SIGTERM, signal.SIGKILL):
            for pid in processes_under(self.scratch):
                try:
                    os.kill(pid, sign)
                except OSError:
                    pass
            if not processes_under(self.scratch):
                break
            time.sleep(2)
        for link in pathlib.Path("/tmp").glob("lcq-*"):
            if link.is_symlink() and str(self.scratch) in os.readlink(link):
                link.unlink(missing_ok=True)
        if self.options.keep:
            print(f"kept {self.scratch}", file=sys.stderr)
        else:
            shutil.rmtree(self.scratch, ignore_errors=True)


def stop_group(child):
    """Gives a child time to clean up after itself, then ends its group."""
    for sign, grace in ((signal.SIGTERM, 20), (signal.SIGKILL, 5)):
        try:
            os.killpg(child.pid, sign)
            child.wait(timeout=grace)
            return
        except subprocess.TimeoutExpired:
            continue
        except OSError:
            return


def processes_under(folder):
    listing = subprocess.run(["ps", "-axo", "pid=,command="], capture_output=True, text=True,
                             errors="replace").stdout
    found = (line.split(None, 1) for line in listing.splitlines())
    return [int(pid) for pid, command in (row for row in found if len(row) == 2)
            if str(folder) in command and int(pid) != os.getpid()]


# The agent and the Latch build under test.


def version_line(program):
    try:
        done = subprocess.run([str(program), "--version"], capture_output=True, text=True,
                              timeout=60, env={**os.environ, "DISABLE_AUTOUPDATER": "1"})
    except (OSError, subprocess.SubprocessError):
        return ""
    return done.stdout.strip() if done.returncode == 0 else ""


def has_version(line, version):
    return version in re.findall(r"[0-9][0-9A-Za-z.+-]*", line)


def find_agent(run, agent, version):
    """(binary, where it came from, its version line), run through a wrapper
    that keeps it offline."""
    installed = shutil.which(agent)
    source, binary = "installed", installed and pathlib.Path(os.path.realpath(installed))
    if not (binary and has_version(version_line(binary), version)):
        source, (package, native) = "npm", NATIVE[agent]
        prefix = run.scratch / "npm"
        prefix.mkdir()
        # The native executable is a package of its own, so no install script runs.
        run.command("npm", "npm", "install", "--prefix", prefix, "--no-audit", "--no-fund",
                    "--ignore-scripts", f"{package}@{version}", cwd=run.scratch)
        found = [path for path in prefix.glob(native)
                 if path.is_file() and os.access(path, os.X_OK)]
        if not found:
            raise CouldNotRun(f"{package}@{version} holds no macOS executable")
        binary = found[0]
    line = version_line(binary)
    if not has_version(line, version):
        raise CouldNotRun(f"asked for {agent} {version} but it reports {line!r}")
    # Run through a name in the scratch folder, so that cleanup can tell this
    # run's agent from any other.
    (run.scratch / "agent").mkdir()
    (run.scratch / "shim").mkdir()
    link, shim = run.scratch / "agent" / agent, run.scratch / "shim" / agent
    link.symlink_to(binary)
    exports = "".join(f"export {key}={shlex.quote(value)}\n" for key, value in run.proxy.env.items())
    shim.write_text(f"#!/bin/sh\n{exports}export DISABLE_AUTOUPDATER=1\n"
                    f'exec {shlex.quote(str(link))} "$@"\n')
    shim.chmod(0o700)
    return shim, source, line


def build(run, tests):
    """Builds Latch and the named test suites, and copies them out of target/,
    which another build may replace at any moment. Returns {name: executable}."""
    wanted = {"latch", "latchd"}
    jobs = [["cargo", "build", "--locked", "-p", "latch", "-p", "latchd", "--bin", "latch",
             "--bin", "latchd"]]
    if tests:
        wanted |= {"watchdog_rules", "vt_fidelity", "snapshot_roundtrip", "latch-lib"}
        jobs.append(["cargo", "test", "--locked", "--no-run", "-p", "latch", "-p", "latch-term",
                     "--lib", "--test", "watchdog_rules", "--test", "vt_fidelity",
                     "--test", "snapshot_roundtrip"])
    folder, built = run.scratch / "bin", {}
    folder.mkdir()
    for number, job in enumerate(jobs):
        _, output = run.command(f"build-{number + 1}", *job, "--message-format=json")
        for line in output.splitlines():
            if not line.startswith("{"):
                continue
            message = json.loads(line)
            if not message.get("executable"):
                continue
            target = message["target"]
            name = "latch-lib" if target["name"] == "latch" and "lib" in target["kind"] \
                else target["name"]
            if name in wanted:
                built[name] = folder / name
                shutil.copy2(message["executable"], built[name])
    if wanted - set(built):
        raise CouldNotRun(f"cargo did not build {sorted(wanted - set(built))}")
    return built


# Codex.


def qualify_codex(run, version):
    programs = build(run, tests=False)
    shim, source, line = find_agent(run, "codex", version)
    report_path, evidence = run.scratch / "queue.json", run.out / "evidence"
    common = [sys.executable, QUEUE_SCRIPT, shim, "--latch", programs["latch"], "--stand-in",
              "--evidence", evidence]
    with concurrent.futures.ThreadPoolExecutor(2) as pool:
        queue = pool.submit(run.command, "queue", *common, "--work-dir", run.scratch / "queue",
                            "--report", report_path, check=False)
        launch = pool.submit(run.command, "launch", *common, "--work-dir", run.scratch / "launch",
                             "--launch-config", run.options.model, check=False)
        (_, queue_log), (launch_status, launch_log) = queue.result(), launch.result()
    if not report_path.is_file():
        raise CouldNotRun("the queue check wrote no report: " + queue_log.strip()[-800:])
    report = json.loads(report_path.read_text())
    run.proxy.refused.update(report.get("refusedConnections", []))
    launch_case = {"case": "launch_settings", "result": "pass"}
    if launch_status:
        launch_case = {"case": "launch_settings", "result": "fail", "scenario": "launch_config",
                       "detail": launch_log.strip().splitlines()[-1][:400] if launch_log.strip()
                       else "no output"}
    cases = report["cases"] + [launch_case]

    baseline_version, baseline = codex_baseline(version)
    for case in cases:
        if case["result"] == "fail":
            observed = evidence / f"{case['scenario']}.trace.txt"
            if observed.is_file():
                case["diff"] = text_diff(baseline.get(case["scenario"], ""), observed.read_text(),
                                         baseline_version or "no earlier record", version)
    listed = (REPO / CODEX_VERSIONS).read_text()
    result = {"versionLine": line, "agentSource": source, "cases": cases,
              "listed": line in listed.splitlines(),
              "notCovered": ["client message ID correlation and resume replay, which are tied to "
                             "exact versions in the code (docs/CODEX_QUEUE_QUALIFICATION.md)"]}
    known = REPO / CODEX_RECORDS / f"{version}.json"
    if known.is_file():
        result["earlierRecord"] = compare(
            known, {c["case"]: c["result"] for c in json.loads(known.read_text())["cases"]}, cases)
    if any(case["result"] != "pass" for case in cases):
        return result, {}

    if result["listed"]:
        return result, {}
    if f'"{line}"' in (REPO / CODEX_VERSIONS).with_name("queue.rs").read_text():
        result["note"] = (f"A test in queue.rs uses {line!r} as an example of an unqualified "
                          "version. Change that example together with the patch.")
    report["cases"] = [{key: case[key] for key in ("case", "result")} for case in cases]
    return result, {
        CODEX_VERSIONS: listed.rstrip("\n") + f"\n{line}\n",
        f"{CODEX_RECORDS}/{version}.json": json.dumps(report, indent=2) + "\n",
        f"{CODEX_RECORDS}/{version}.trace.txt": join_traces(evidence),
    }


def join_traces(evidence):
    return "\n".join(f"# {path.name.removesuffix('.trace.txt')}\n{path.read_text()}"
                     for path in sorted(evidence.glob("*.trace.txt")))


def split_traces(text):
    parts = re.split(r"^# (\w+)\n", text, flags=re.MULTILINE)[1:]
    return {name: body.rstrip("\n") + "\n" for name, body in zip(parts[::2], parts[1::2])}


def version_key(text):
    return tuple(int(part) for part in re.findall(r"\d+", text))


def codex_baseline(version):
    """The event orders of the newest other release that passed."""
    traces = {path.name.removesuffix(".trace.txt"): path
              for path in (REPO / CODEX_RECORDS).glob("*.trace.txt")}
    older = sorted((name for name in traces if name != version), key=version_key)
    newest = older[-1] if older else version if version in traces else None
    return newest, split_traces(traces[newest].read_text()) if newest else {}


# Claude Code.


def qualify_claude(run, version):
    programs = build(run, tests=True)
    shim, source, line = find_agent(run, "claude", version)
    env = {"PATH": f"{shim.parent}:{os.environ['PATH']}"}
    names = subprocess.run([sys.executable, str(CAPTURE_SCRIPT), "--list-unattended"],
                           capture_output=True, text=True, check=True).stdout.split()
    overlay = run.scratch / "overlay"
    for folder in (VT, COMPOSER):
        shutil.copytree(REPO / folder, overlay / folder)
    (overlay / "docs").mkdir()
    shutil.copy(REPO / COVERAGE, overlay / COVERAGE)
    baseline = screens(run, programs, REPO, "baseline")

    def record(name):
        _, output = run.command(f"record-{name}", sys.executable, CAPTURE_SCRIPT, "--root",
                                overlay, name, env=env, check=False)
        return "wrote " + name in output

    attempts, pending, problems, launch = dict.fromkeys(names, 0), names, {}, None
    for jobs in (4, 2, 1)[:RECORDINGS]:
        with concurrent.futures.ThreadPoolExecutor(jobs) as pool:
            started = launch is None and pool.submit(claude_launch, run, programs, shim, version)
            written = dict(zip(pending, pool.map(record, pending)))
            launch = started.result() if started else launch
        for name in pending:
            attempts[name] += 1
        if not any(written.values()) and len(written) == len(names):
            raise CouldNotRun("no screen could be recorded; see logs/record-*.log")
        observed, problems = judge_screens(run, programs, overlay, names)
        problems.update({name: "the recording is empty"
                         for name, wrote in written.items() if not wrote})
        pending = sorted(problems)
        if not pending:
            break

    cases = [launch]
    for name in names:
        case = {"case": name, "result": "fail" if name in problems else "pass",
                "recordings": attempts[name]}
        if name in problems:
            case.update(detail=problems[name],
                        diff=screen_diff(baseline, observed, name, earlier_version(name), version))
        cases.append(case)
    cases.append(rule_suites(run, programs, overlay, problems))
    for name in names:
        shutil.copytree(overlay / case_folder(name), run.out / "evidence/recordings" / name)
    result = {"versionLine": line, "agentSource": source, "cases": cases, "notCovered": [
        "claude-code-remote-control-prompt, which needs a claude.ai sign-in (scripts/capture-vt.py)",
        "the rate limit prompts, which have synthetic fixtures only"]}
    tracked = [name for name in names if earlier_version(name) == version]
    if tracked:
        result["earlierRecord"] = compare(f"{len(tracked)} tracked fixtures",
                                          dict.fromkeys(tracked, "pass"), cases)
    if any(case["result"] != "pass" for case in cases):
        return result, {}

    # A screen already recorded from this release stays as it is tracked.
    changed, files = [name for name in names if name not in tracked], {}
    if not changed:
        return result, {}
    for name in names:
        folder = case_folder(name)
        if name in tracked:
            shutil.copytree(REPO / folder, overlay / folder, dirs_exist_ok=True)
            continue
        meta = overlay / folder / "meta.json"
        value = json.loads(meta.read_text())
        block = value.get("watchdog") or {}
        if "version_note" in block and earlier_version(name):
            block["version_note"] = block["version_note"].replace(earlier_version(name), version)
        meta.write_text(json.dumps(value, indent=2, ensure_ascii=False) + "\n")
        for part in ("input.bin", "meta.json"):
            files[f"{folder}/{part}"] = (overlay / folder / part).read_bytes()
    suite(run, programs["watchdog_rules"], "coverage", overlay, "the_coverage_document_is_current",
          env={"LATCH_UPDATE_WATCHDOG_COVERAGE": "1"})
    files[COVERAGE] = (overlay / COVERAGE).read_bytes()
    files[f"{CLAUDE_RECORDS}/{version}.json"] = json.dumps({
        "claudeVersion": line, "result": "pass", "latchRevision": revision(),
        "platform": sys.platform, "cases": [{key: case[key] for key in ("case", "result")}
                                            for case in cases]}, indent=2) + "\n"
    return result, files


def case_folder(name):
    return f"{COMPOSER if (REPO / COMPOSER / name).is_dir() else VT}/{name}"


def earlier_version(name):
    try:
        meta = json.loads((REPO / case_folder(name) / "meta.json").read_text())
    except OSError:
        return None
    return meta.get("recorded", {}).get("agent_version")


def suite(run, program, name, root, *arguments, env=None):
    """Runs a test binary on the fixtures under `root`; returns (status, output)."""
    crate = "latch-term" if program.name in ("vt_fidelity", "snapshot_roundtrip") else "latch"
    return run.command(name, program, *arguments, cwd=REPO / "crates" / crate, check=False,
                       env={"LATCH_FIXTURE_ROOT": str(root), **(env or {})})


def screens(run, programs, root, name):
    report = run.scratch / f"screens-{name}.json"
    report.unlink(missing_ok=True)
    _, output = suite(run, programs["watchdog_rules"], f"screens-{name}", root,
                      "screens_are_reported_on_request", env={"LATCH_SCREEN_REPORT": str(report)})
    if not report.is_file():
        raise CouldNotRun("the screens could not be read: " + output.strip()[-800:])
    return json.loads(report.read_text())


def judge_screens(run, programs, overlay, names):
    """What the new recordings show, and {case: why it is not as it must be}."""
    with concurrent.futures.ThreadPoolExecutor(3) as pool:
        report = pool.submit(screens, run, programs, overlay, "candidate")
        composer = pool.submit(suite, run, programs["latch-lib"], "composer", overlay,
                               "composer_tests::")
        terminal = pool.submit(suite, run, programs["vt_fidelity"], "terminal", overlay)
        observed = report.result()
        problems = screen_problems(observed, names)
        for label, (status, output) in (("the prompt reader", composer.result()),
                                        ("the terminal model", terminal.result())):
            if not status:
                continue
            named = [name for name in names if re.search(rf"\b{re.escape(name)}\b(?!-)", output)]
            if not named:
                group = COMPOSER if label == "the prompt reader" else VT
                named = [name for name in names if case_folder(name).startswith(group + "/")]
            for name in named:
                problems.setdefault(name, f"{label} no longer reads this screen as expected")
    return observed, problems


def screen_problems(observed, names):
    problems = {}
    for name in names:
        screen = observed.get(name) or {}
        if screen.get("expected") != screen.get("observed"):
            problems[name] = (f"expected {describe(screen.get('expected'))}, "
                              f"the rules saw {describe(screen.get('observed'))}")
        elif screen.get("signature_expected") != screen.get("signature_observed"):
            problems[name] = "the screen is no longer recognised as Claude Code"
    return problems


def describe(observation):
    if not observation:
        return "nothing"
    text = f"{observation['rule_id']} ({observation['kind']})"
    return text + (f" {json.dumps(observation['retry_at'])}" if "retry_at" in observation else "")


def rule_suites(run, programs, overlay, problems):
    """Every rule test on the new recordings. The timing test reads only
    200x50 fixtures, which no recording replaces, and fails on a busy Mac."""
    jobs = [("rules", "watchdog_rules", ["--skip", "the_coverage_document_is_current", "--skip",
                                         "a_full_evaluation_of_a_200x50_screen"]),
            ("composer", "latch-lib", ["composer_tests::"]),
            ("terminal", "vt_fidelity", []), ("snapshots", "snapshot_roundtrip", [])]
    with concurrent.futures.ThreadPoolExecutor(len(jobs)) as pool:
        done = list(pool.map(lambda job: suite(run, programs[job[1]], job[0], overlay, *job[2]),
                             jobs))
    failed, ran = [], 0
    for (name, _, _), (status, output) in zip(jobs, done):
        ran += sum(map(int, re.findall(r"^test result: \w+\. (\d+) passed", output, re.MULTILINE)))
        if status:
            failed += re.findall(r"^test (\S+) \.\.\. FAILED", output, re.MULTILINE) or [name]
    if failed:
        because = "; these include the failed screens above" if problems else ""
        return {"case": "rule_suites", "result": "fail",
                "detail": f"failed: {', '.join(sorted(failed))}{because}. See logs/"}
    return {"case": "rule_suites", "result": "pass", "detail": f"{ran} tests"}


def claude_launch(run, programs, shim, version):
    """One turn in a session hosted by Latch: the flags Latch adds are accepted,
    both of its plugins load, and the turn's boundaries are recorded."""
    capture = load(CAPTURE_SCRIPT)
    api, config = capture.MockApi(), pathlib.Path(capture._claude_home())
    root = run.scratch / "hosted"
    root.mkdir()
    keep = ("HOME", "USER", "LOGNAME", "SHELL", "LANG", "TMPDIR")
    env = {key: os.environ[key] for key in keep if key in os.environ}
    env.update(api.env, PATH=f"{shim.parent}:{os.environ['PATH']}", TERM="xterm-256color",
               CLAUDE_CONFIG_DIR=str(config), LATCH_HOME=str(root / "h"),
               LATCHD_SOCKET_DIR=str(root / "s"))
    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 30, 100, 0, 0))
    session = subprocess.Popen(
        [str(programs["latch"]), "run", "--name", "qualify", "--", str(shim),
         *capture.CLAUDE_TUI[1:], "default"],
        stdin=slave, stdout=slave, stderr=slave, cwd=capture.PROJECT, env=env,
        start_new_session=True)
    os.close(slave)
    output = bytearray()

    def drain():
        try:
            while chunk := os.read(master, 65536):
                output.extend(chunk)
        except OSError:
            pass

    threading.Thread(target=drain, daemon=True).start()

    def missing(expected):
        seen = set()
        for path in (root / "h/sessions").glob("*/conversation-source-hooks.jsonl"):
            for row in path.read_text(errors="replace").splitlines():
                try:
                    value = json.loads(row)
                except ValueError:
                    continue  # still being written
                seen.add(value.get("bridge_event") or value.get("hook_event_name"))
                if value.get("bridge_event") == "hello" and value.get("claude_version") != version:
                    return [f"the bridge to report {version}, not {value.get('claude_version')}"]
        return [name for name in expected if name not in seen]

    def wait(expected, seconds=45):
        end = min(time.monotonic() + seconds, run.deadline)
        while missing(expected) and time.monotonic() < end and session.poll() is None:
            time.sleep(0.2)
        return missing(expected)

    try:
        absent = wait(["hello", "SessionStart"])
        if not absent:
            time.sleep(2)  # the composer is drawn after the hooks ran
            os.write(master, b"please go on")
            time.sleep(1)
            os.write(master, b"\r")
            absent = wait(["turn.start", "Stop", "turn.complete"])
        if absent:
            (run.out / "evidence").mkdir(exist_ok=True)
            (run.out / "evidence/hosted_launch.output.bin").write_bytes(
                capture.scrub(bytes(output)))
            return {"case": "hosted_launch", "result": "fail",
                    "detail": "Latch did not record: " + ", ".join(absent)}
        return {"case": "hosted_launch", "result": "pass"}
    finally:
        for path in (root / "h/sessions").glob("ses_*"):
            subprocess.run([str(programs["latch"]), "stop", path.name], env=env, timeout=20,
                           stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=False)
        stop_group(session)
        shutil.rmtree(config, ignore_errors=True)


# Results.


def text_diff(before, after, before_name, after_name):
    lines = list(difflib.unified_diff(before.splitlines(), after.splitlines(), before_name,
                                      after_name, lineterm="", n=3))
    return "\n".join(line.rstrip() for line in lines)


def screen_diff(baseline, observed, name, before, after):
    old, new = ("\n".join((report.get(name) or {}).get("rows") or [])
                for report in (baseline, observed))
    return text_diff(*(re.sub(r"[ \t]+$", "", text, flags=re.MULTILINE) for text in (old, new)),
                     f"{name} in {before or 'an unrecorded version'}", f"{name} in {after}")


def compare(source, earlier, cases):
    """Whether this run agrees with what was recorded for the same release."""
    now = {case["case"]: case["result"] for case in cases}
    different = sorted(name for name, result in earlier.items() if now.get(name) != result)
    if isinstance(source, pathlib.Path):
        source = str(source.relative_to(REPO))
    return {"source": source, "cases": len(earlier), "different": different}


def revision():
    return subprocess.run(["git", "-C", str(REPO), "describe", "--always", "--dirty"],
                          capture_output=True, text=True).stdout.strip()


def shown(path):
    return str(path.relative_to(REPO) if path.is_relative_to(REPO) else path)


def make_patch(files, scratch):
    """A patch, for `git apply`, that gives the repository these files."""
    folder = scratch / "patch"
    for name, content in files.items():
        new = folder / "b" / name
        new.parent.mkdir(parents=True, exist_ok=True)
        new.write_bytes(content if isinstance(content, bytes) else content.encode())
        if (REPO / name).is_file():
            old = folder / "a" / name
            old.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(REPO / name, old)
    (folder / "a").mkdir(exist_ok=True)
    env = {**os.environ, "GIT_CONFIG_GLOBAL": "/dev/null", "GIT_CONFIG_SYSTEM": "/dev/null"}
    # --no-prefix, because the two folders are already named a and b.
    patch = subprocess.run(["git", "diff", "--no-index", "--no-prefix", "--binary", "a", "b"],
                           cwd=folder, capture_output=True, env=env).stdout
    check = subprocess.run(["git", "apply", "--check", "-"], cwd=REPO, input=patch,
                           capture_output=True, env=env)
    if check.returncode:
        raise CouldNotRun("the prepared patch does not apply: " + check.stderr.decode()[-400:])
    return patch


def summary(result):
    title = {"codex": "Codex", "claude": "Claude Code"}[result["agent"]]
    lines = [f"# {title} {result['version']}: {result['result']}", ""]
    if result["result"] == "error":
        lines += ["The check could not run, so it says nothing about this release.", "",
                  "```", result["error"], "```"]
        return "\n".join(lines) + "\n"
    failed = [case for case in result["cases"] if case["result"] != "pass"]
    lines.append(f"{len(result['cases']) - len(failed)} of {len(result['cases'])} cases passed "
                 f"in {result['seconds']} seconds against Latch `{result['latchRevision']}`.")
    earlier = result.get("earlierRecord")
    if earlier:
        lines.append(f"Earlier result for this release ({earlier['source']}): " + (
            "different for " + ", ".join(earlier["different"]) if earlier["different"]
            else f"reproduced, {earlier['cases']} of {earlier['cases']}") + ".")
    lines.append("")
    if result["patch"]:
        lines += ["Review `change.patch`, then apply it with "
                  f"`git apply {result['patch']}`. Nothing was changed or committed."]
    elif failed:
        lines += ["No change was prepared. " + (
            "This version is already listed, so builds with that list still turn its queue on."
            if result.get("listed") else
            "The queue stays off for this version." if result["agent"] == "codex" else
            "The screens it recorded are in `evidence/recordings/`.")]
    else:
        lines += ["This release is already recorded as qualified; there is nothing to change."]
    if result.get("note"):
        lines += ["", result["note"]]
    lines += ["", "| Case | Result | Detail |", "| --- | --- | --- |"]
    for case in result["cases"]:
        detail = case.get("detail", "")
        if case.get("recordings", 1) > 1:
            detail = f"{detail}; " * bool(detail) + f"recorded {case['recordings']} times"
        detail = detail.replace("|", "\\|").replace("\n", " ")
        lines.append(f"| `{case['case']}` | {case['result']} | {detail} |")
    for case in failed:
        if case.get("diff"):
            shown = case["diff"].splitlines()
            lines += ["", f"## {case['case']}", "", "````diff", *shown[:DIFF_LINES], "````"]
            if len(shown) > DIFF_LINES:
                lines.append(f"{len(shown) - DIFF_LINES} more lines are in `result.json`.")
    lines += ["", "Not covered: " + "; ".join(result["notCovered"]) + "."]
    if result["refusedConnections"]:
        lines += ["", "Outside connections refused: "
                  + ", ".join(f"`{host}`" for host in result["refusedConnections"]) + "."]
    return "\n".join(lines) + "\n"


def qualify(options):
    started = time.monotonic()
    result = {"agent": options.agent, "version": options.version, "result": "error",
              "latchRevision": revision(), "platform": sys.platform, "patch": None,
              "startedAt": datetime.datetime.now(datetime.timezone.utc).isoformat(
                  timespec="seconds")}
    run = Run(options)
    for sign in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP):
        signal.signal(sign, run.stop)
    try:
        found, files = {"codex": qualify_codex, "claude": qualify_claude}[options.agent](
            run, options.version)
        result.update(found)
        if files:
            (run.out / "change.patch").write_bytes(make_patch(files, run.scratch))
            result["patch"] = shown(run.out / "change.patch")
        result["result"] = "pass" if all(case["result"] == "pass" for case in result["cases"]) \
            else "fail"
    except (CouldNotRun, OSError, ValueError, subprocess.SubprocessError) as error:
        result["error"] = f"{error}".replace(str(pathlib.Path.home()), "~")[-1500:]
    finally:
        run.close()
    result.update(refusedConnections=sorted(run.proxy.refused), seconds=round(time.monotonic() - started))
    (run.out / "result.json").write_text(json.dumps(result, indent=2, ensure_ascii=False) + "\n")
    text = summary(result)
    (run.out / "summary.md").write_text(text)
    print(text)
    print(f"Written to {shown(run.out)}/")
    return {"pass": 0, "fail": 1}.get(result["result"], 2)


def self_test():
    """The judgements and the prepared change, without an agent or a build."""
    def ask(text, *outputs):
        return {"input": [{"role": "user", "content": [{"text": text}]}] + [
            {"type": "function_call_output", "output": output} for output in outputs],
            "tools": [{"name": "exec_command"}]}

    slow = "Run the shell command sleep 20 immediately, then reply only DONE."
    assert next_step(ask("Reply only HELLO. Do not use any tools.")) == ("say", "HELLO")
    assert next_step(ask(slow))[2]["cmd"] == "sleep 20"
    assert next_step(ask(slow, "Process running with session ID 7"))[1] == "write_stdin"
    assert next_step(ask(slow, "exited 0")) == ("say", "DONE")

    good = {"rule_id": "claude.permission", "kind": "permission"}
    screen = {"expected": good, "observed": good, "signature_expected": True,
              "signature_observed": True, "rows": ["Do you want to proceed?"]}
    missed = dict(screen, observed=None, rows=["Proceed?"])
    assert screen_problems({"a": screen}, ["a"]) == {}
    assert "the rules saw nothing" in screen_problems({"a": missed}, ["a"])["a"]
    assert "Claude Code" in screen_problems({"a": dict(screen, signature_observed=False)},
                                            ["a"])["a"]
    diff = screen_diff({"a": screen}, {"a": missed}, "a", "1.0.0", "1.0.1")
    assert "-Do you want to proceed?" in diff and "+Proceed?" in diff

    assert has_version("codex-cli 0.180.0", "0.180.0") and has_version("2.1.9 (Claude Code)", "2.1.9")
    assert not has_version("codex-cli 0.180.0-alpha.1", "0.180.0")
    assert version_key("0.180.0") > version_key("0.99.9")
    assert split_traces("# one\na\n\n# two\nb\n") == {"one": "a\n", "two": "b\n"}

    with tempfile.TemporaryDirectory() as folder:
        listed = (REPO / CODEX_VERSIONS).read_text()
        patch = make_patch({CODEX_VERSIONS: listed + "codex-cli 999.0.0\n",
                            f"{CODEX_RECORDS}/999.0.0.json": "{}\n",
                            f"{VT}/new/input.bin": b"\x00\x1b\xff"}, pathlib.Path(folder))
    assert b"+codex-cli 999.0.0" in patch and b"GIT binary patch" in patch

    result = {"agent": "claude", "version": "1.0.1", "result": "fail", "seconds": 1,
              "latchRevision": "x", "patch": None, "notCovered": ["y"], "refusedConnections": [],
              "cases": [{"case": "a", "result": "fail", "detail": "p|q", "diff": diff}]}
    text = summary(result)
    assert "0 of 1 cases passed" in text and "+Proceed?" in text and "p\\|q" in text
    print("self-test passed")


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("agent", nargs="?", choices=["codex", "claude"])
    parser.add_argument("version", nargs="?", help="for example 0.180.0")
    parser.add_argument("--out", help="default: target/agent-qualification/<agent>-<version>; "
                                      "an earlier result there is replaced")
    parser.add_argument("--minutes", type=float, default=30,
                        help="time limit, including builds (default: %(default)s)")
    parser.add_argument("--model", default="gpt-6.1-sol",
                        help="Codex model named by the launch settings check (default: %(default)s)")
    parser.add_argument("--keep", action="store_true", help="keep the scratch folder")
    parser.add_argument("--self-test", action="store_true",
                        help="check the judgements; no agent or build needed")
    options = parser.parse_args()
    if options.self_test:
        self_test()
        return 0
    if not options.agent or not re.fullmatch(r"\d+\.\d+\.\d+(-[0-9A-Za-z.]+)?",
                                             options.version or ""):
        parser.error("give an agent and an exact version, such as: codex 0.180.0")
    if sys.platform != "darwin":
        parser.error("qualification runs on macOS only")
    options.out = options.out or REPO / "target/agent-qualification" / \
        f"{options.agent}-{options.version}"
    return qualify(options)


if __name__ == "__main__":
    sys.exit(main())
