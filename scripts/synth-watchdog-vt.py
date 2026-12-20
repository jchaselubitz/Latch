#!/usr/bin/env python3
"""Write the hand-authored (synthetic) watchdog cases in fixtures/vt/.

The watchdog screen rules (crates/latch/src/watchdog/rules/) need one positive
screen per rule and size, plus negatives: the prompt quoted in assistant output,
printed by `cat` in a shell, left stale above newer output, an idle shell, a
quiet build, a spinner-only redraw and a pager. Most of those prompts have not
been captured from a live agent yet (see docs/WATCHDOG_COVERAGE.md), so this
script authors them as VT byte streams in the existing fixture format.

Every case it writes carries `"synthetic": true` in meta.json, and so does its
`watchdog` block. Layouts are modeled on the recorded Claude Code 2.1.221 and
Codex screens in this directory where those exist; prompt wording that has no
recording is the author's best reading of the agent and is labelled as such.
A live capture (scripts/capture-vt.py) replaces a synthetic case by name.

    scripts/synth-watchdog-vt.py          # write every case
    scripts/synth-watchdog-vt.py --check  # fail if a case on disk differs
"""

from __future__ import annotations

import argparse
import json
import os
import sys
import textwrap

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
VT_DIR = os.path.join(ROOT, "fixtures", "vt")
GENERATOR = "scripts/synth-watchdog-vt.py"

SIZES = [(80, 24), (100, 30), (200, 50)]
SHELL = "user@host:~/project$"

ESC = "\x1b"
DIM = ESC + "[2m"
UNDIM = ESC + "[22m"
ACCENT = ESC + "[38;5;153m"
RESET = ESC + "[0m"

CLAUDE_MODEL = "Layout modeled on the recorded Claude Code 2.1.221 TUI (claude-code-startup, claude-code-turn)"
CODEX_MODEL = "Layout modeled on the Codex TUI (inline viewport, › pointer, indented footer)"

# --- Screen pieces ----------------------------------------------------------


def wrap(text, width, indent=" ", hanging=None):
    hanging = indent if hanging is None else hanging
    return textwrap.wrap(
        text,
        width=width - 1,
        initial_indent=indent,
        subsequent_indent=hanging,
        break_on_hyphens=False,
    )


def rule(cols):
    return "─" * cols


def claude_banner():
    return [
        "",
        " ▐▛███▜▌   Claude Code v2.1.221",
        "▝▜█████▛▘  default model · API Usage Billing",
        "  ▘▘ ▝▝    ~/project",
        "",
    ]


def claude_frame(cols):
    return [rule(cols), "❯ ", rule(cols), "  ⏸ manual mode on · ? for shortcuts · ← for agents"]


def codex_header():
    return [
        "╭────────────────────────────────────────────╮",
        "│ >_ OpenAI Codex (v0.177.3)                 │",
        "│                                            │",
        "│ model:     default        /model to change │",
        "│ directory: ~/project                       │",
        "╰────────────────────────────────────────────╯",
        "",
    ]


def codex_composer():
    return ["› Ask Codex to do anything", "", "  100% context left · ? for shortcuts"]


# --- Prompts, as each rule expects to see them --------------------------------


def claude_trust(cols):
    rows = ["", rule(cols), " Accessing workspace:", "", " /home/user/project", ""]
    rows += wrap(
        "Quick safety check: Is this a project you created or one you trust? (Like your "
        "own code, a well-known open source project, or work from your team). If not, take "
        "a moment to review what's in this folder first.",
        cols,
    )
    rows += [
        "",
        " Claude Code'll be able to read, edit, and execute files here.",
        "",
        " Security guide",
        "",
        " ❯ 1. Yes, I trust this folder",
        "   2. No, exit",
        "",
        " Enter to confirm · Esc to cancel",
    ]
    return rows


def claude_trust_this_folder(cols):
    """The 2.1.353 dialog, as captured in claude-code-trust-prompt-this-folder."""
    rows = ["", rule(cols), " Trust this folder?", "", " /home/user/project", ""]
    rows += wrap(
        "Files here can run code without asking. Learn more: https://code.claude.com/docs",
        cols,
    )
    return rows + [
        "",
        " ❯ No, exit",
        "   Yes, I trust this folder",
        "",
        " enter to confirm · esc to cancel",
    ]


def claude_permission(cols):
    return [
        rule(cols),
        " Bash command",
        "",
        "   touch build/marker",
        "   Create the marker file the test expects",
        "",
        " Do you want to proceed?",
        " ❯ 1. Yes",
        "   2. Yes, and don't ask again for touch commands in this project",
        "   3. No, and tell Claude what to do differently (esc)",
        "",
        " Esc to cancel · Tab to amend · ctrl+e to explain",
    ]


def claude_choice(cols):
    return [
        rule(cols),
        " ☐ Approach",
        "",
        " Which approach should we take for the cache?",
        "",
        " ❯ 1. In-memory LRU",
        "      Fast, but lost on restart",
        "   2. On-disk store",
        "      Survives restarts",
        "   3. Type something.",
        "",
        " Enter to select · ↑/↓ to navigate · Esc to cancel",
    ]


def claude_confirmation(cols):
    return [
        rule(cols),
        " Clear the conversation and start the plan with a fresh context?",
        "",
        " ❯ 1. Yes",
        "   2. No",
        "",
        " Enter to confirm · Esc to cancel",
    ]


def claude_rate_limit_dialog(cols):
    return [
        rule(cols),
        " You've hit your limit · resets 3pm (Europe/Berlin)",
        "",
        " What do you want to do?",
        "",
        " ❯ 1. Stop and wait for limit to reset",
        "   2. Upgrade your plan",
        "",
        " Enter to confirm · Esc to cancel",
    ]


def claude_login_result():
    return [
        "❯ fix the failing test",
        "",
        "● Login expired · Please run /login",
        "",
        "✻ Churned for 0s",
    ]


def claude_rate_limit_result():
    return [
        "❯ fix the failing test",
        "",
        "● You've hit your limit · resets 11:30pm",
        "",
        "✻ Worked for 2s",
    ]


def claude_retry(attempt="3/10"):
    return [
        "❯ run the tests",
        "",
        "● I'll run the test suite.",
        "",
        "✶ Pondering… (12s · esc to interrupt)",
        "  ⎿  API Error (Connection error.) · Retrying in 4 seconds… (attempt %s)" % attempt,
    ]


def claude_remote_control(cols):
    """Heading and option texts are strings of the 2.1.353 binary; the layout is
    that of its other dialogs, not a capture."""
    return [
        rule(cols),
        " Turn on remote control?",
        "",
        " Control your Claude Code sessions from your phone or claude.ai.",
        " Opens a secure connection to claude.ai.",
        "",
        " ❯ 1. Yes",
        "   2. Never mind",
        "",
        " enter to confirm · esc to cancel",
    ]


DRAFT = "also rename the marker file"


def claude_drafted_frame(cols):
    return [rule(cols), "❯ " + DRAFT, rule(cols), "  ⏸ manual mode on"]


def claude_held(dialog):
    """The 2.1.353 form of a dialog raised over a draft, as captured in
    claude-code-permission-held: no pointer, another footer, the composer."""

    def rows(cols):
        body = [row.replace("❯", " ") for row in dialog(cols)[:-1]]
        return body + [" Send or clear your message to answer · ctrl+s to stash", ""] + claude_drafted_frame(cols)

    return rows


def claude_inline_retry(cols):
    """The 2.1.353 countdown, as captured in claude-code-api-retry."""
    text = (
        "Connection refused — a firewall or proxy may be blocking it (ECONNREFUSED) · "
        "retrying in 25s · attempt 8/10"
    )
    return wrap(text, cols, indent="✻ ", hanging="  ")


def codex_trust(cols):
    rows = ["> You are in /home/user/project", ""]
    rows += wrap(
        "Do you trust the contents of this directory? Working with untrusted contents "
        "comes with higher risk of prompt injection.",
        cols,
        indent="  ",
    )
    rows += ["", "› 1. Yes, continue", "  2. No, quit", "", "  Press enter to continue"]
    return rows


def codex_trust_folder_access(cols):
    """The 0.177.3 dialog, as captured in codex-trust-prompt-no-update-check."""
    rows = ["", "  Folder access", "  /home/user/project", ""]
    rows += wrap(
        "Trust this folder? Codex can read, edit, and run files here, subject to your "
        "permission settings. Folder settings can run code automatically, even without a "
        "model request. Continue only if you trust these files. Your trust decision will be saved.",
        cols,
        indent="  ",
    )
    rows += ["", "› 1. Trust and continue", "  2. Back to Agent Command Center", "",
             "  enter continue · esc back · ⌃c quit"]
    return rows


def codex_update(cols):
    """The 0.177.3 update prompt, as captured in codex-update-prompt."""
    return [
        "",
        "  Update available · 0.177.3 → 0.177.4",
        "  Release notes: https://example.invalid/codex/releases/0.177.4",
        "",
        "› 1. Update now (runs `brew upgrade --cask codex`)",
        "  2. Skip",
        "  3. Skip until next version",
        "",
        "  enter continue · esc skip",
    ]


def codex_sign_in(cols):
    return [
        "  >_ Welcome to Codex, OpenAI's command-line coding agent",
        "",
        "  Sign in with ChatGPT to use Codex as part of your paid plan",
        "  or connect an API key for usage-based billing",
        "",
        "› 1. Sign in with ChatGPT",
        "     Usage included with Plus, Pro, Business, and Enterprise plans",
        "  2. Sign in with Device Code",
        "     Sign in from another device with a one-time code",
        "  3. Provide your own API key",
        "     Pay for what you use",
        "",
        "  Press enter to continue",
    ]


def codex_approval(cols):
    return [
        "  Would you like to run the following command?",
        "",
        "  Reason: Create the marker file the test expects",
        "",
        "  $ touch build/marker",
        "",
        "› 1. Yes, proceed (y)",
        "  2. Yes, and don't ask again for this command (a)",
        "  3. No, and tell Codex what to do differently (esc)",
        "",
        "  Press enter to confirm or esc to cancel",
    ]


def codex_rate_limit(cols, at_clock=False):
    tail = "try again at 3:05 PM." if at_clock else "try again in 2 hours 5 minutes."
    text = (
        "You've hit your usage limit. Upgrade to Pro (https://example.invalid/pricing), "
        "or " + tail
    )
    return ["› fix the failing test", ""] + wrap(text, cols, indent="■ ", hanging="  ")


def codex_retry(cols, count="2/5"):
    return [
        "› run the tests",
        "",
        "• Reconnecting... %s (12s • esc to interrupt)" % count,
        "  └ stream disconnected before completion: error sending request",
    ]


def codex_gave_up(cols):
    return ["› run the tests", ""] + codex_gave_up_cell(cols)


def codex_gave_up_cell(cols):
    text = "stream disconnected before completion: exceeded retry limit, last status: 503 Service Unavailable"
    return wrap(text, cols, indent="■ ", hanging="  ")


def codex_unauthorized_cell(cols):
    text = "unexpected status 401 Unauthorized: Missing bearer or basic authentication in header"
    return wrap(text, cols, indent="■ ", hanging="  ")


def codex_server_error_cell(cols):
    text = "unexpected status 500 Internal Server Error: upstream request failed"
    return wrap(text, cols, indent="■ ", hanging="  ")


def codex_usage_limit_cell(cols):
    return codex_rate_limit(cols)[2:]


def codex_exit_summary():
    """What Codex prints after its viewport is cleared, before the shell prompt."""
    return [
        "",
        "Token usage: total=12,345 input=10,000 (+ 8,000 cached) output=2,345",
        "To continue this session, run codex resume 0199a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b",
    ]


# --- Screens ------------------------------------------------------------------


def bottom_anchored(rows_top, rows_bottom, height):
    """Top content, blank filler, then the bottom block: the full-screen TUI."""
    room = height - len(rows_bottom)
    top = rows_top[-room:] if room > 0 else []
    return top + [""] * (room - len(top)) + rows_bottom


def claude_tui(cols, height, transcript, bottom=None):
    bottom = claude_frame(cols) if bottom is None else bottom
    return bottom_anchored(claude_banner() + transcript + [""], bottom, height)


def claude_in_tui(dialog):
    def screen(cols, height):
        transcript = ["❯ make the build pass", "", "● I'll start by looking at the build.", ""]
        return Screen(claude_tui(cols, height, transcript, dialog(cols)), alt=True)

    return screen


def claude_result(lines):
    def screen(cols, height):
        return Screen(claude_tui(cols, height, lines()), alt=True)

    return screen


def codex_tui(cols, history, bottom=None):
    bottom = codex_composer() if bottom is None else bottom
    return codex_header() + history + [""] + bottom


class Screen:
    def __init__(self, rows, alt=False, spinner=None):
        self.rows = rows
        self.alt = alt
        # (row index, [frame texts]) redrawn in place before the final paint.
        self.spinner = spinner


def quoted_claude(prompt_rows):
    """The prompt's rows inside an assistant reply, above an idle composer."""

    def screen(cols, height):
        body = ["  " + row.strip() for row in prompt_rows(cols - 2) if not set(row.strip()) <= {"─"}]
        transcript = ["❯ what does that prompt look like?", "", "● It looks like this:", ""]
        transcript += body + ["", "✻ Worked for 3s"]
        return Screen(claude_tui(cols, height, transcript), alt=True)

    return screen


def quoted_codex(prompt_rows):
    def screen(cols, height):
        body = ["    " + row.strip() for row in prompt_rows(cols - 4)]
        history = ["› what does that prompt look like?", "", "• It looks like this:", ""] + body
        return Screen(codex_tui(cols, history)[-height:])

    return screen


def shell_cat(prompt_rows):
    def screen(cols, height):
        rows = [SHELL + " cat prompt.txt"] + prompt_rows(cols) + [SHELL]
        return Screen(rows[-height:])

    return screen


def stale_claude(prompt_rows):
    """The prompt answered, newer output below it, an idle composer last."""

    def screen(cols, height):
        rows = prompt_rows(cols) + ["", "● Done: the marker file exists.", "", "✻ Worked for 2s", ""]
        rows += claude_frame(cols)
        return Screen(rows[-height:])

    return screen


def stale_codex(prompt_rows):
    def screen(cols, height):
        rows = prompt_rows(cols) + ["", "• Ran touch build/marker", "  └ (no output)", ""]
        rows += codex_composer()
        return Screen(rows[-height:])

    return screen


def trailing_primary(prompt_rows):
    def screen(cols, height):
        return Screen(prompt_rows(cols)[-height:])

    return screen


def full_alternate(prompt_rows):
    """A full-screen view on the alternate screen, drawn from the top."""

    def screen(cols, height):
        return Screen(prompt_rows(cols)[:height], alt=True)

    return screen


def codex_history(history):
    def screen(cols, height):
        return Screen(codex_tui(cols, history(cols))[-height:])

    return screen


def codex_bottom(dialog):
    def screen(cols, height):
        history = ["› make the build pass", "", "• I'll start by creating the marker file.", ""]
        return Screen(codex_tui(cols, history, dialog(cols))[-height:])

    return screen


def codex_exit(history, tail=None):
    """Codex has ended: its history cells stay on the primary screen, its exit
    summary (or a fatal error line) follows, then the shell prompt."""

    def screen(cols, height):
        rows = codex_header() + history(cols)
        rows += codex_exit_summary() if tail is None else tail
        rows += [SHELL]
        return Screen(rows[-height:])

    return screen


def codex_exit_turn(cell):
    return codex_exit(lambda cols: ["› run the tests", ""] + cell(cols))


# --- Cases --------------------------------------------------------------------


# Rules whose current version is not 1; keep in step with crates/latch/src/watchdog/rules.
RULE_VERSIONS = {
    "claude.workspace_trust": 3,
    "claude.remote_control": 2,
    "claude.permission": 2,
    "claude.choice": 2,
    "claude.rate_limit": 2,
    "claude.login_required": 2,
    "claude.api_retry": 3,
    "codex.project_trust": 2,
    "codex.stream_retry": 2,
}


def expect(rule_id, category, kind, retry_at=None):
    value = {"rule_id": rule_id, "rule_version": RULE_VERSIONS.get(rule_id, 1), "category": category, "kind": kind}
    if retry_at is not None:
        value["retry_at"] = retry_at
    return value


RULES = {
    # rule id: (agent, short name, positive screen, prompt rows for negatives, expectation)
    "claude.workspace_trust": (
        "claude",
        "trust",
        trailing_primary(claude_trust),
        claude_trust,
        expect("claude.workspace_trust", "needs_input", "workspace_trust"),
        "Trust dialog wording and layout from the captured claude-code-trust-prompt case.",
    ),
    "claude.remote_control": (
        "claude",
        "remote-control",
        claude_in_tui(claude_remote_control),
        claude_remote_control,
        expect("claude.remote_control", "needs_input", "confirmation"),
        "The default-on question: heading wording from the 2.1.353 binary; option and footer layout not captured.",
    ),
    "claude.permission": (
        "claude",
        "permission",
        claude_in_tui(claude_permission),
        claude_permission,
        expect("claude.permission", "needs_input", "permission"),
        "Dialog rows as the connector tests paint them (jsonl/tests.rs permission_dialog); footer wording not captured.",
    ),
    "claude.choice": (
        "claude",
        "choice",
        claude_in_tui(claude_choice),
        claude_choice,
        expect("claude.choice", "needs_input", "choice"),
        "AskUserQuestion layout and footer wording not captured.",
    ),
    "claude.rate_limit": (
        "claude",
        "rate-limit",
        claude_in_tui(claude_rate_limit_dialog),
        claude_rate_limit_dialog,
        expect(
            "claude.rate_limit",
            "rate_limited",
            "rate_limit",
            {"type": "clock_time", "hour": 15, "minute": 0, "zone": "Europe/Berlin"},
        ),
        "Limit dialog wording not captured.",
    ),
    "claude.login_required": (
        "claude",
        "login",
        claude_result(claude_login_result),
        lambda cols: claude_login_result(),
        expect("claude.login_required", "sign_in_required", "sign_in"),
        "Result row wording from the captured claude-code-turn case.",
    ),
    "claude.api_retry": (
        "claude",
        "api-retry",
        claude_result(claude_retry),
        lambda cols: claude_retry(),
        expect(
            "claude.api_retry",
            "connection_problem",
            "retrying",
            {"type": "after", "seconds": 4},
        ),
        "Retry status row wording not captured.",
    ),
    "codex.project_trust": (
        "codex",
        "trust",
        trailing_primary(codex_trust),
        codex_trust,
        expect("codex.project_trust", "needs_input", "workspace_trust"),
        "Trust prompt wording not captured.",
    ),
    "codex.update_prompt": (
        "codex",
        "update",
        full_alternate(codex_update),
        codex_update,
        expect("codex.update_prompt", "needs_input", "choice"),
        "Update prompt wording and layout from the captured codex-update-prompt case (0.177.3).",
    ),
    "codex.sign_in": (
        "codex",
        "sign-in",
        trailing_primary(codex_sign_in),
        codex_sign_in,
        expect("codex.sign_in", "sign_in_required", "sign_in"),
        "Sign-in picker wording not captured; the browser-wait variant is captured (codex-startup).",
    ),
    "codex.approval": (
        "codex",
        "approval",
        codex_bottom(codex_approval),
        codex_approval,
        expect("codex.approval", "needs_input", "permission"),
        "Approval view wording not captured.",
    ),
    "codex.rate_limit": (
        "codex",
        "rate-limit",
        codex_history(codex_rate_limit),
        codex_rate_limit,
        expect(
            "codex.rate_limit",
            "rate_limited",
            "rate_limit",
            {"type": "after", "seconds": 7500},
        ),
        "Usage-limit error cell wording not captured.",
    ),
    "codex.stream_retry": (
        "codex",
        "stream-retry",
        codex_history(codex_retry),
        codex_retry,
        expect("codex.stream_retry", "connection_problem", "retrying"),
        "Reconnecting status wording not captured.",
    ),
}

# Captured positives at 100x30 already cover these; no synthetic twin needed.
CAPTURED_POSITIVE_SIZES = {"claude.login_required": (100, 30), "codex.update_prompt": (100, 30)}


def cases():
    out = {}
    for rule_id, (agent, short, positive, prompt, want, basis) in RULES.items():
        model = (CLAUDE_MODEL if agent == "claude" else CODEX_MODEL) + ". " + basis
        prefix = "wd-%s-%s" % (agent, short)
        for cols, rows in SIZES:
            if CAPTURED_POSITIVE_SIZES.get(rule_id) == (cols, rows):
                continue
            out["%s-%dx%d" % (prefix, cols, rows)] = dict(
                agent=agent, rule=rule_id, variant="positive", size=(cols, rows),
                screen=positive, expect=want, signature=True, modeled_on=model,
                description="%s prompt, live, at %dx%d." % (rule_id, cols, rows),
            )
        quoted = quoted_claude(prompt) if agent == "claude" else quoted_codex(prompt)
        stale = stale_claude(prompt) if agent == "claude" else stale_codex(prompt)
        negatives = [
            ("quoted", quoted, True, "The %s prompt quoted in assistant output above an idle composer."),
            ("shell-cat", shell_cat(prompt), False, "The %s prompt text printed by cat in a shell, prompt below it."),
            ("stale", stale, True, "The %s prompt answered and left above newer output and an idle composer."),
        ]
        for variant, screen, signature, text in negatives:
            out["%s-%s" % (prefix, variant)] = dict(
                agent=agent if signature else None, rule=rule_id, variant=variant, size=(100, 30),
                screen=screen, expect=None, signature=signature, modeled_on=model,
                description=text % rule_id,
            )

    # Extra positives for the second form or kind of a rule.
    out["wd-claude-choice-confirmation-100x30"] = dict(
        agent="claude", rule="claude.choice", variant="positive", size=(100, 30),
        screen=claude_in_tui(claude_confirmation),
        expect=expect("claude.choice", "needs_input", "confirmation"), signature=True,
        modeled_on=CLAUDE_MODEL + ". Confirmation wording not captured.",
        description="A Yes/No selection dialog is reported as a confirmation.",
    )
    out["wd-claude-rate-limit-result-100x30"] = dict(
        agent="claude", rule="claude.rate_limit", variant="positive", size=(100, 30),
        screen=claude_result(claude_rate_limit_result),
        expect=expect("claude.rate_limit", "rate_limited", "rate_limit",
                      {"type": "clock_time", "hour": 23, "minute": 30}),
        signature=True, modeled_on=CLAUDE_MODEL + ". Limit result wording not captured.",
        description="The limit result row above an idle composer, reset time without a zone.",
    )
    trust_model = (
        CLAUDE_MODEL + ". Wording and layout from the captured "
        "claude-code-trust-prompt-this-folder case (2.1.353)."
    )
    trust = claude_trust_this_folder
    for variant, screen, signature, text in (
        ("positive", trailing_primary(trust), True, "The 2.1.353 trust dialog, live, at 80x24."),
        ("quoted", quoted_claude(trust), True,
         "The 2.1.353 trust dialog quoted in assistant output above an idle composer."),
        ("shell-cat", shell_cat(trust), False,
         "The 2.1.353 trust dialog printed by cat in a shell, prompt below it."),
        ("stale", stale_claude(trust), True,
         "The 2.1.353 trust dialog answered and left above newer output and an idle composer."),
    ):
        live = variant == "positive"
        out["wd-claude-trust-this-folder-" + ("80x24" if live else variant)] = dict(
            agent="claude" if signature else None, rule="claude.workspace_trust", variant=variant,
            size=(80, 24) if live else (100, 30), screen=screen,
            expect=expect("claude.workspace_trust", "needs_input", "workspace_trust") if live else None,
            signature=signature, modeled_on=trust_model, description=text,
        )
    held_model = CLAUDE_MODEL + ". Held form from the captured claude-code-permission-held case (2.1.353)."
    for cols, rows in ((80, 24), (200, 50)):
        out["wd-claude-permission-held-%dx%d" % (cols, rows)] = dict(
            agent="claude", rule="claude.permission", variant="positive", size=(cols, rows),
            screen=claude_in_tui(claude_held(claude_permission)),
            expect=expect("claude.permission", "needs_input", "permission"), signature=True,
            modeled_on=held_model,
            description="A permission dialog held back by a draft in the composer, at %dx%d." % (cols, rows),
        )
        out["wd-claude-api-retry-inline-%dx%d" % (cols, rows)] = dict(
            agent="claude", rule="claude.api_retry", variant="positive", size=(cols, rows),
            screen=lambda cols, height: Screen(
                claude_tui(
                    cols, height, ["❯ run the tests", ""] + claude_inline_retry(cols),
                    [rule(cols), "❯ ", rule(cols), "  ⏸ manual mode on · esc to interrupt"],
                ),
                alt=True,
            ),
            expect=expect("claude.api_retry", "connection_problem", "retrying", {"type": "after", "seconds": 25}),
            signature=True,
            modeled_on=CLAUDE_MODEL + ". Countdown from the captured claude-code-api-retry case (2.1.353).",
            description="The 2.1.353 retry countdown in the activity row, at %dx%d." % (cols, rows),
        )

    def held_quoted(cols, height):
        body = ["  " + row.strip() for row in claude_held(claude_permission)(cols - 2)[1:-5]]
        transcript = ["❯ what does a held prompt look like?", "", "⏺ It looks like this:", ""] + body
        transcript += ["", "✻ Worked for 3s"]
        return Screen(claude_tui(cols, height, transcript, claude_drafted_frame(cols)), alt=True)

    out["wd-claude-permission-held-quoted"] = dict(
        agent="claude", rule="claude.permission", variant="quoted", size=(100, 30),
        screen=held_quoted, expect=None, signature=False, modeled_on=held_model,
        description="A held permission dialog quoted in assistant output above a composer with a draft.",
    )
    out["wd-codex-trust-folder-access-80x24"] = dict(
        agent="codex", rule="codex.project_trust", variant="positive", size=(80, 24),
        screen=full_alternate(codex_trust_folder_access),
        expect=expect("codex.project_trust", "needs_input", "workspace_trust"), signature=True,
        modeled_on=CODEX_MODEL + ". Wording and layout from the captured codex-trust-prompt-no-update-check case (0.177.3).",
        description="The 0.177.3 folder-trust dialog (@2 wording) on the alternate screen at 80x24.",
    )
    unverified = " Final-attempt and give-up wording not captured: unverified against a real agent."
    out["wd-claude-api-retry-final-100x30"] = dict(
        agent="claude", rule="claude.api_retry", variant="positive", size=(100, 30),
        screen=claude_result(lambda: claude_retry("10/10")),
        expect=expect("claude.api_retry", "connection_problem", "retries_exhausted"), signature=True,
        modeled_on=CLAUDE_MODEL + "." + unverified,
        description="The retry countdown on its final attempt (10/10): retries exhausted.",
    )
    out["wd-codex-stream-retry-final-100x30"] = dict(
        agent="codex", rule="codex.stream_retry", variant="positive", size=(100, 30),
        screen=codex_history(lambda cols: codex_retry(cols, "5/5")),
        expect=expect("codex.stream_retry", "connection_problem", "retries_exhausted"), signature=True,
        modeled_on=CODEX_MODEL + "." + unverified,
        description="The reconnecting status on its final attempt (5/5): retries exhausted.",
    )
    out["wd-codex-stream-retry-gave-up-80x24"] = dict(
        agent="codex", rule="codex.stream_retry", variant="positive", size=(80, 24),
        screen=codex_history(codex_gave_up),
        expect=expect("codex.stream_retry", "connection_problem", "retries_exhausted"), signature=True,
        modeled_on=CODEX_MODEL + "." + unverified,
        description="The error cell Codex prints when it stops retrying a stream, wrapped at 80 columns.",
    )
    out["wd-codex-rate-limit-clock-200x50"] = dict(
        agent="codex", rule="codex.rate_limit", variant="positive", size=(200, 50),
        screen=codex_history(lambda cols: codex_rate_limit(cols, at_clock=True)),
        expect=expect("codex.rate_limit", "rate_limited", "rate_limit",
                      {"type": "clock_time", "hour": 15, "minute": 5}),
        signature=True, modeled_on=CODEX_MODEL + ". Usage-limit wording not captured.",
        description="The usage-limit cell with a wall-clock retry time.",
    )

    # codex.exit_error: the shell screen Codex leaves behind when it ends.
    exit_model = (
        CODEX_MODEL + ". No capture of Codex ending: the exit summary, the fatal ERROR line and "
        "the error wording are the author's reading of Codex, unverified against a real agent."
    )

    def exit_case(name, size, screen, expect_class, description, agent="codex"):
        want = None
        if expect_class is not None:
            category, kind = {
                "rate_limit": ("rate_limited", "rate_limit"),
                "auth": ("sign_in_required", "sign_in"),
            }.get(expect_class, ("connection_problem", "retries_exhausted"))
            want = expect("codex.exit_error", category, kind)
            want["class"] = expect_class
        variant = "positive" if expect_class is not None else name.rsplit("-", 1)[-1]
        if name.endswith("shell-cat"):
            variant = "shell-cat"
        out["wd-codex-exit-error-" + name] = dict(
            agent=agent, rule="codex.exit_error", variant=variant, size=size, screen=screen,
            expect=want, signature=False, modeled_on=exit_model, description=description,
        )

    exit_case("80x24", (80, 24), codex_exit_turn(codex_gave_up_cell), "retry_limit",
              "Codex ended after giving up on a stream; the shell prompt is back. 80x24.")
    exit_case("100x30", (100, 30), codex_exit_turn(codex_usage_limit_cell), "rate_limit",
              "Codex ended on its usage-limit error; the shell prompt is back. 100x30.")
    exit_case("200x50", (200, 50), codex_exit_turn(codex_unauthorized_cell), "auth",
              "Codex ended on an HTTP 401 error; the shell prompt is back. 200x50.")
    exit_case("api-100x30", (100, 30),
              codex_exit(lambda cols: ["› run the tests", ""] + codex_server_error_cell(cols), tail=[""]),
              "api_error", "Codex ended on an HTTP 500 error, with no exit summary.")
    exit_case("fatal-100x30", (100, 30),
              codex_exit(lambda cols: ["› run the tests", "", "• I'll run the test suite."],
                         tail=["", "ERROR: Failed to start the session: connection refused"]),
              "fatal", "Codex printed a fatal ERROR line as it ended.")
    exit_case("quoted", (100, 30),
              codex_exit(lambda cols: ["› what does that error look like?", "", "• It looks like this:", ""]
                         + ["    " + row.strip() for row in codex_gave_up_cell(cols - 4)]),
              None, "The give-up error quoted in Codex's answer, then Codex ended normally.")
    exit_case("stale", (100, 30),
              codex_exit(lambda cols: ["› run the tests", ""] + codex_gave_up_cell(cols)
                         + ["", "› try again", "", "• Ran cargo test", "  └ test result: ok.", "",
                            "• The tests pass now."]),
              None, "An earlier give-up error above a later successful turn, then Codex ended.")
    exit_case("shell-cat", (100, 30), shell_cat(codex_gave_up_cell), None,
              "The give-up error printed by cat in a plain shell, prompt below it.", agent=None)

    # Shared negatives: evaluated against every rule of both agents.
    shell_history = [SHELL + " ls", "Cargo.toml  README.md  src", SHELL + " git status --short", " M src/lib.rs"]
    out["wd-shell-idle"] = dict(
        agent=None, rule=None, variant="idle-shell", size=(100, 30),
        screen=lambda cols, height: Screen(shell_history + [SHELL]), expect=None, signature=False,
        modeled_on="A bash prompt.", description="An idle shell prompt: no rule matches.",
    )
    out["wd-shell-quiet-build"] = dict(
        agent=None, rule=None, variant="quiet-build", size=(100, 30),
        screen=lambda cols, height: Screen(shell_history + [SHELL + " cargo build --quiet"]),
        expect=None, signature=False, modeled_on="A bash prompt.",
        description="A build running with no output yet: no rule matches.",
    )

    def pager(prompt_rows, agent):
        def screen(cols, height):
            body = prompt_rows(cols)
            rows = body + [""] * (height - len(body) - 1) + ["(END)"]
            return Screen(rows[-height:], alt=True)
        return screen

    out["wd-shell-pager-claude-permission"] = dict(
        agent=None, rule="claude.permission", variant="pager", size=(100, 30),
        screen=pager(claude_permission, "claude"), expect=None, signature=False,
        modeled_on="less on the alternate screen.",
        description="A Claude permission dialog's text shown in a pager on the alternate screen.",
    )
    out["wd-shell-pager-codex-approval"] = dict(
        agent=None, rule="codex.approval", variant="pager", size=(100, 30),
        screen=pager(codex_approval, "codex"), expect=None, signature=False,
        modeled_on="less on the alternate screen.",
        description="A Codex approval prompt's text shown in a pager on the alternate screen.",
    )

    def claude_spinner(cols, height):
        transcript = ["❯ make the build pass", "", "● I'll start by looking at the build.", "",
                      "✻ Thinking… (1s · esc to interrupt)"]
        rows = claude_tui(cols, height, transcript)
        index = rows.index("✻ Thinking… (1s · esc to interrupt)")
        frames = ["%s Thinking… (%ds · esc to interrupt)" % ("✢✳✶✻✽"[n % 5], n // 4 + 1) for n in range(40)]
        rows[index] = frames[-1]
        return Screen(rows, alt=True, spinner=(index, frames))

    def codex_spinner(cols, height):
        history = ["› make the build pass", "", "• Working (1s • esc to interrupt)"]
        rows = codex_tui(cols, history)
        index = rows.index("• Working (1s • esc to interrupt)")
        frames = ["%s Working (%ds • esc to interrupt)" % ("•◦"[n % 2], n // 4 + 1) for n in range(40)]
        rows[index] = frames[-1]
        return Screen(rows, spinner=(index, frames))

    out["wd-claude-spinner"] = dict(
        agent="claude", rule=None, variant="spinner", size=(100, 30), screen=claude_spinner,
        expect=None, signature=True, modeled_on=CLAUDE_MODEL + ".",
        description="Claude Code working: only the spinner row is redrawn. No rule matches.",
    )
    out["wd-codex-spinner"] = dict(
        agent="codex", rule=None, variant="spinner", size=(100, 30), screen=codex_spinner,
        expect=None, signature=True, modeled_on=CODEX_MODEL + ".",
        description="Codex working: only the status row is redrawn. No rule matches.",
    )
    out["wd-codex-idle"] = dict(
        agent="codex", rule=None, variant="idle-agent", size=(100, 30),
        screen=lambda cols, height: Screen(codex_tui(cols, [])), expect=None, signature=True,
        modeled_on=CODEX_MODEL + ".", description="Codex idle at its composer: signature only.",
    )
    return out


# --- Encoding -----------------------------------------------------------------


def styled(row):
    stripped = row.strip()
    if stripped and set(stripped) <= {"─"}:
        return DIM + row + UNDIM
    if stripped.startswith(("❯ 1.", "❯ 2.", "❯ 3.", "› 1.", "› 2.", "› 3.")):
        return ACCENT + row + RESET
    return row


def encode(screen, cols, height):
    for row in screen.rows:
        assert len(row) <= cols, "row wider than %d: %r" % (cols, row)
    assert len(screen.rows) <= height, "screen taller than %d" % height
    out = []
    if screen.alt:
        out.append(ESC + "[?1049h" + ESC + "[?2004h" + ESC + "[?25l")
        out.append(ESC + "[?2026h" + ESC + "[2J")
        for index, row in enumerate(screen.rows):
            if row:
                out.append("%s[%d;1H%s" % (ESC, index + 1, styled(row)))
        out.append(ESC + "[?2026l")
    else:
        out.append(ESC + "[H" + ESC + "[2J")
        out.append("\r\n".join(styled(row) for row in screen.rows))
    if screen.spinner:
        index, frames = screen.spinner
        for frame in frames:
            out.append("%s[%d;1H%s[2K%s" % (ESC, index + 1, ESC, frame))
    out.append(ESC + "[?25h")
    return "".join(out).encode("utf-8")


def write_case(name, spec, check):
    cols, height = spec["size"]
    screen = spec["screen"](cols, height)
    data = encode(screen, cols, height)
    last = next(row for row in reversed(screen.rows) if row.strip())
    meta = {
        "name": name,
        "description": spec["description"],
        "size": {"cols": cols, "rows": height},
        "synthetic": True,
        "authored": {"generator": GENERATOR, "term": "xterm-256color", "bytes": len(data)},
        "watchdog": {
            "agent": spec["agent"],
            "agent_version": None,
            "synthetic": True,
            "modeled_on": spec["modeled_on"],
            "rule": spec["rule"],
            "variant": spec["variant"],
            "expect": spec["expect"],
            "signature": spec["signature"],
        },
    }
    expected = {
        "description": "Hand-authored screen; the stream paints exactly these rows.",
        "size": {"cols": cols, "rows": height},
        "alternate_screen": screen.alt,
        "contains": [last.strip()],
    }
    files = {
        "input.bin": data,
        "meta.json": (json.dumps(meta, indent=2, ensure_ascii=False) + "\n").encode("utf-8"),
        "expected.json": (json.dumps(expected, indent=2, ensure_ascii=False) + "\n").encode("utf-8"),
    }
    case_dir = os.path.join(VT_DIR, name)
    stale = []
    for filename, content in files.items():
        path = os.path.join(case_dir, filename)
        current = open(path, "rb").read() if os.path.exists(path) else None
        if current != content:
            stale.append(path)
            if not check:
                os.makedirs(case_dir, exist_ok=True)
                with open(path, "wb") as handle:
                    handle.write(content)
    return stale


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true", help="fail if any case differs")
    args = parser.parse_args()
    stale = []
    all_cases = cases()
    for name in sorted(all_cases):
        stale += write_case(name, all_cases[name], args.check)
    if args.check and stale:
        print("synthetic watchdog fixtures are out of date:", *stale, sep="\n  ", file=sys.stderr)
        return 1
    print("%d synthetic watchdog cases %s" % (len(all_cases), "checked" if args.check else "written"))
    return 0


if __name__ == "__main__":
    sys.exit(main())
