#!/usr/bin/env python3
"""Qualifies each new Codex release, on the Mac that has the Codex sign-in.

`check` asks npm for the latest @openai/codex. If it is not yet qualified on
origin/main and has no recorded result, it installs that release and builds
origin/main in its own directory, runs scripts/qualify-codex-queue.py, and:

  pass   opens a pull request that adds the version (never merges it)
  fail   opens an issue naming the failing cases
  error  retries on later runs; opens an issue after three attempts

`install` runs `check` every six hours with launchd; `uninstall` stops it.
See docs/CODEX_QUEUE_QUALIFICATION.md.
"""
import argparse
import fcntl
import json
import os
import pathlib
import plistlib
import shutil
import subprocess
import sys

REPO = pathlib.Path(__file__).resolve().parent.parent
VERSIONS = "crates/latch/src/observer/codex/qualified-versions.txt"
RECORDS = "planning/codex-qualification"
LABEL = "io.cooperativ.latch.codex-qualification"
STATE = pathlib.Path.home() / "Library/Application Support/Latch/codex-qualification"
PLIST = pathlib.Path.home() / f"Library/LaunchAgents/{LABEL}.plist"
ATTEMPTS = 3


def run(*command, cwd=None, check=True, timeout=1800):
    done = subprocess.run([str(part) for part in command], cwd=cwd, capture_output=True,
                          text=True, timeout=timeout)
    if check and done.returncode:
        raise RuntimeError(f"{' '.join(map(str, command[:3]))} failed: {done.stderr.strip()[-800:]}")
    return done.stdout.strip()


def listed(text):
    return [line.strip() for line in text.splitlines()
            if line.strip() and not line.startswith("#")]


def read_json(path):
    try:
        return json.loads(path.read_text())
    except (OSError, ValueError):
        return {}


def settled(record):
    """Whether this release needs no further run."""
    if record.get("result") in ("pass", "fail"):
        return bool(record.get("published"))
    return record.get("attempts", 0) >= ATTEMPTS and bool(record.get("published"))


def table(report):
    lines = [f"| {c['case']} | {c['result']} | {c.get('detail', '')} |" for c in report["cases"]]
    return "\n".join(["| Case | Result | Detail |", "| --- | --- | --- |"] + lines)


def publish(clone, version, report, dry_run):
    """Puts the outcome in front of a person. Returns the URL or a note."""
    number = version.split()[-1]
    result = report["result"]
    body = (f"Automated live qualification of `{version}` against Latch `{report['latchRevision']}`: "
            f"**{result}**.\n\n{table(report)}\n" if report["cases"] else
            f"The qualification of `{version}` could not run {ATTEMPTS} times:\n\n"
            f"```\n{report.get('error', '')}\n```\n")
    if result != "pass":
        title = f"Codex {number} queue qualification: {result}"
        body += "\nThe host queue stays off for this version.\n"
        if dry_run:
            return f"dry run: would open issue '{title}'\n{body}"
        existing = run("gh", "issue", "list", "--state", "all", "--search",
                       f'in:title "{title}"', "--json", "url", "--jq", ".[0].url", cwd=clone)
        return existing or run("gh", "issue", "create", "--title", title, "--body", body, cwd=clone)

    require_pass(report)
    branch = f"codex-qualify/{number}"
    title = f"Qualify Codex {number} for the host queue"
    body += ("\nReview the results before merging; merging enables the queue for this version "
             "in the next release.\n")
    if not dry_run:
        existing = run("gh", "pr", "list", "--state", "all", "--head", branch, "--json", "url",
                       "--jq", ".[0].url", cwd=clone)
        if existing:
            return existing
    run("git", "checkout", "-f", "-B", branch, "origin/main", cwd=clone)
    versions = clone / VERSIONS
    versions.write_text(versions.read_text().rstrip("\n") + f"\n{version}\n")
    record = clone / RECORDS / f"{number}.json"
    record.parent.mkdir(parents=True, exist_ok=True)
    record.write_text(json.dumps(report, indent=2) + "\n")
    run("git", "add", VERSIONS, record.relative_to(clone), cwd=clone)
    run("git", "commit", "-m", title, cwd=clone)
    if dry_run:
        return f"dry run: would push {branch}\n" + run("git", "show", "--stat", "-p", cwd=clone)
    # The branch belongs to this job: no PR exists for it, so a leftover from an
    # interrupted run is safe to replace.
    run("git", "push", "--force", "-u", "origin", branch, cwd=clone)
    return run("gh", "pr", "create", "--base", "main", "--head", branch, "--title", title,
               "--body", body, cwd=clone)


def require_pass(report):
    """A version is only ever proposed from a complete passing report."""
    if report["result"] != "pass" or not report["cases"] or \
            any(case["result"] != "pass" for case in report["cases"]):
        raise RuntimeError("refusing to propose a version without a passing result")


def prepare_clone(state, origin):
    clone = state / "repo"
    if not (clone / ".git").is_dir():
        run("git", "clone", origin, clone)
    run("git", "fetch", "origin", "main", cwd=clone)
    run("git", "checkout", "-f", "--detach", "origin/main", cwd=clone)
    return clone


def codex_binary(state, number):
    prefix = state / "codex" / number
    run("npm", "install", "--prefix", prefix, "--no-audit", "--no-fund", f"@openai/codex@{number}")
    # Prefer the native executable over npm's node launcher.
    native = [path for path in prefix.glob("node_modules/@openai/codex*/vendor/*/*/codex*")
              if path.name == "codex" and os.access(path, os.X_OK)]
    return native[0] if native else prefix / "node_modules/.bin/codex"


def qualify(state, clone, number, report_path):
    codex = codex_binary(state, number)
    run("cargo", "build", "--locked", "-p", "latch", "-p", "latchd",
        "--target-dir", clone / "target", cwd=clone, timeout=3600)
    report_path.unlink(missing_ok=True)
    log = state / "results" / f"{number}.log"
    with log.open("w") as output:
        subprocess.run([sys.executable, str(clone / "scripts/qualify-codex-queue.py"), str(codex),
                        "--latch", str(clone / "target/debug/latch"), "--report", str(report_path), "--work-dir", str(state / "work")],
                       stdout=output, stderr=subprocess.STDOUT, timeout=3600)
    report = read_json(report_path)
    if not report:
        raise RuntimeError("no report was written: " + log.read_text()[-800:])
    return report


def check(options):
    state = pathlib.Path(options.state).expanduser()
    (state / "results").mkdir(parents=True, exist_ok=True)
    lock = (state / "lock").open("w")
    try:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except BlockingIOError:
        print("another check is running")
        return 0
    number = options.version or run("npm", "view", "@openai/codex", "version")
    version = f"codex-cli {number}"
    clone = prepare_clone(state, run("git", "remote", "get-url", "origin", cwd=REPO))
    if not (clone / VERSIONS).is_file():
        print(f"origin/main has no {VERSIONS} yet; nothing to do", file=sys.stderr)
        return 2
    if version in listed((clone / VERSIONS).read_text()) and not options.force:
        print(f"{version} is already qualified")
        return 0
    record_path = state / "results" / f"{number}.json"
    record = {} if options.force else read_json(record_path)
    if settled(record):
        print(f"{version} already has a recorded result: {record['result']} "
              f"{record.get('published')}")
        return 0

    # A finished result that was never published is published, not rerun.
    if record.get("result") not in ("pass", "fail") and record.get("attempts", 0) < ATTEMPTS:
        attempts = record.get("attempts", 0) + 1
        try:
            record = qualify(state, clone, number, state / "results" / f"{number}.report.json")
        except (RuntimeError, OSError, subprocess.SubprocessError) as error:
            record = {"result": "error", "cases": [], "error": str(error)[-1500:],
                      "latchRevision": "unknown"}
        record.update(codexVersion=version, attempts=attempts)
        if not options.dry_run:
            record_path.write_text(json.dumps(record, indent=2) + "\n")
        print(f"{version}: {record['result']}")

    if record["result"] == "error" and record["attempts"] < ATTEMPTS:
        print(f"will retry: {record.get('error', 'see the log')}", file=sys.stderr)
        return 2
    record["published"] = publish(clone, version, record, options.dry_run)
    print(record["published"])
    if not options.dry_run:
        record_path.write_text(json.dumps(record, indent=2) + "\n")
    return {"pass": 0, "fail": 1}.get(record["result"], 2)


def install(options):
    missing = [tool for tool in ("git", "gh", "npm", "node", "cargo") if not shutil.which(tool)]
    if missing:
        sys.exit("not on PATH: " + ", ".join(missing))
    state = pathlib.Path(options.state).expanduser().resolve()
    state.mkdir(parents=True, exist_ok=True)
    PLIST.parent.mkdir(parents=True, exist_ok=True)
    PLIST.write_bytes(plistlib.dumps({
        "Label": LABEL,
        "ProgramArguments": [sys.executable, str(pathlib.Path(__file__).resolve()), "check",
                             "--state", str(state)],
        "EnvironmentVariables": {"PATH": os.environ["PATH"]},
        "StartInterval": 6 * 60 * 60,
        "RunAtLoad": True,
        "ProcessType": "Background",
        "StandardOutPath": str(state / "watch.log"),
        "StandardErrorPath": str(state / "watch.log"),
    }))
    domain = f"gui/{os.getuid()}"
    run("launchctl", "bootout", f"{domain}/{LABEL}", check=False)
    run("launchctl", "bootstrap", domain, PLIST)
    print(f"installed {PLIST}\nlog: {state / 'watch.log'}")


def uninstall(_):
    run("launchctl", "bootout", f"gui/{os.getuid()}/{LABEL}", check=False)
    PLIST.unlink(missing_ok=True)
    print("uninstalled; recorded results were kept")


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("command", choices=["check", "install", "uninstall"])
    parser.add_argument("--state", default=str(STATE), help="default: %(default)s")
    parser.add_argument("--version", help="check this release instead of the latest")
    parser.add_argument("--force", action="store_true", help="run again despite a recorded result")
    parser.add_argument("--dry-run", action="store_true",
                        help="run the check but push, open and record nothing")
    options = parser.parse_args()
    return {"check": check, "install": install, "uninstall": uninstall}[options.command](options)


if __name__ == "__main__":
    sys.exit(main() or 0)
