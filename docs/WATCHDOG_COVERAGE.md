# Watchdog screen-rule coverage

Generated from the rule metadata in `crates/latch/src/watchdog/rules/` and the `watchdog` blocks of `fixtures/vt/*/meta.json` by `crates/latch/tests/watchdog_rules.rs`. Do not edit by hand; regenerate with

```sh
LATCH_UPDATE_WATCHDOG_COVERAGE=1 cargo test -p latch --test watchdog_rules
```

**Languages: English only** (decision D10). A rule matches only the English UI of its agent; a session whose agent runs in another language, or at a version no captured fixture covers, must be reported with `limited` coverage.

A **captured** fixture is raw PTY output recorded from the live agent (`scripts/capture-vt.py`). A **synthetic** fixture is a hand-authored screen (`scripts/synth-watchdog-vt.py`) modeled on recorded layouts; it proves the rule's logic, not that the agent still draws that prompt that way. Only captured fixtures count as covered versions.

## Summary

| Rule | Agent | Category | Kinds | Versions covered by captured fixtures | Positives (captured / synthetic) | Negatives |
| --- | --- | --- | --- | --- | --- | --- |
| `claude.workspace_trust@3` | Claude Code | `needs_input` | `workspace_trust` | 2.1.346, 2.1.353, unrecorded | 3 / 4 | 6 |
| `claude.remote_control@2` | Claude Code | `needs_input` | `confirmation` | 2.1.353 | 1 / 3 | 3 |
| `claude.permission@2` | Claude Code | `needs_input` | `permission` | 2.1.353 | 2 / 5 | 5 |
| `claude.rate_limit@2` | Claude Code | `rate_limited` | `rate_limit` | none (synthetic only) | 0 / 4 | 3 |
| `claude.choice@2` | Claude Code | `needs_input` | `choice`, `confirmation` | 2.1.353 | 5 / 4 | 3 |
| `claude.login_required@2` | Claude Code | `sign_in_required` | `sign_in` | 2.1.221, 2.1.353 | 2 / 2 | 3 |
| `claude.api_retry@3` | Claude Code | `connection_problem` | `retrying`, `retries_exhausted` | 2.1.353 | 2 / 6 | 3 |
| `claude.signature@1` | Claude Code | signature | — | 2.1.221, 2.1.346, 2.1.353, unrecorded | 0 / 0 | 0 |
| `codex.sign_in@1` | Codex | `sign_in_required` | `sign_in` | unrecorded | 1 / 3 | 3 |
| `codex.project_trust@2` | Codex | `needs_input` | `workspace_trust` | 0.177.3 | 1 / 4 | 3 |
| `codex.update_prompt@1` | Codex | `needs_input` | `choice` | 0.177.3 | 1 / 2 | 3 |
| `codex.approval@1` | Codex | `needs_input` | `permission` | none (synthetic only) | 0 / 3 | 4 |
| `codex.rate_limit@1` | Codex | `rate_limited` | `rate_limit` | none (synthetic only) | 0 / 4 | 3 |
| `codex.stream_retry@2` | Codex | `connection_problem` | `retrying`, `retries_exhausted` | none (synthetic only) | 0 / 5 | 3 |
| `codex.exit_error@1` | Codex | exit: `rate_limited`, `sign_in_required`, `connection_problem` | `rate_limit`, `sign_in`, `retries_exhausted` | none (synthetic only) | 0 / 5 | 3 |
| `codex.signature@1` | Codex | signature | — | 0.177.3, unrecorded | 0 / 0 | 0 |

## Rules

### `claude.workspace_trust@3`

- **Agent:** Claude Code
- **Prompt:** Startup workspace-trust dialog ("Yes, I trust this folder" / "No, exit")
- **Required evidence:** Primary screen; an "Enter to confirm" footer (any case) within two blank rows of the options, as the last content on the screen; and either exactly two numbered options with the ❯ pointer on one, option 1 "Yes, I trust…", option 2 "No…", or (2.1.346 and later) exactly two adjacent unnumbered, aligned options "No, exit" and "Yes, I trust…" in either order with the ❯ pointer on one, under an "Accessing workspace:" or (@3, 2.1.353) "Trust this folder?" heading in the same dialog.
- **Languages:** en
- **Positive fixtures:** `claude-code-trust-prompt` (100x30, captured, version not recorded); `claude-code-trust-prompt-this-folder` (100x30, captured, v2.1.353); `claude-code-trust-prompt-unnumbered` (100x30, captured, v2.1.346); `wd-claude-trust-100x30` (100x30, synthetic); `wd-claude-trust-200x50` (200x50, synthetic); `wd-claude-trust-80x24` (80x24, synthetic); `wd-claude-trust-this-folder-80x24` (80x24, synthetic)
- **Negative (quoted):** `wd-claude-trust-quoted` (100x30, synthetic); `wd-claude-trust-this-folder-quoted` (100x30, synthetic)
- **Negative (shell-cat):** `wd-claude-trust-shell-cat` (100x30, synthetic); `wd-claude-trust-this-folder-shell-cat` (100x30, synthetic)
- **Negative (stale):** `wd-claude-trust-stale` (100x30, synthetic); `wd-claude-trust-this-folder-stale` (100x30, synthetic)
- **Known gaps:**
  - Older trust dialogs ("Do you trust the files in this folder?" with "Yes, proceed") are not matched.
  - The first captured fixture did not record the Claude Code version; the unnumbered dialog is captured from 2.1.346 and 2.1.353.

### `claude.remote_control@2`

- **Agent:** Claude Code
- **Prompt:** Remote Control confirmation: the /remote-control dialog ("Enable Remote Control" / "Never mind"), or the question asked before it turns on by default ("Turn on remote control?", "Keep remote control on?")
- **Required evidence:** (@2, 2.1.353) Exactly two numbered options with the ❯ pointer on one, option 1 "Enable Remote Control…", option 2 "Never mind…", under a "Remote Control" heading in the same dialog, and an "Enter to confirm" footer (any case) within two blank rows as the last content on the screen. Or a row reading exactly "Turn on remote control?" or "Keep remote control on?", within twelve rows above a ❯ pointer row and under no rule line in between; an "Esc to …" or "Enter to …" footer below the pointer as the last content on the screen. The options may be numbered or not.
- **Languages:** en
- **Positive fixtures:** `claude-code-remote-control-prompt` (100x30, captured, v2.1.353); `wd-claude-remote-control-100x30` (100x30, synthetic); `wd-claude-remote-control-200x50` (200x50, synthetic); `wd-claude-remote-control-80x24` (80x24, synthetic)
- **Negative (quoted):** `wd-claude-remote-control-quoted` (100x30, synthetic)
- **Negative (shell-cat):** `wd-claude-remote-control-shell-cat` (100x30, synthetic)
- **Negative (stale):** `wd-claude-remote-control-stale` (100x30, synthetic)
- **Known gaps:**
  - The default-on question ("Turn on remote control?", "Keep remote control on?") has no live capture: the headings are strings of the 2.1.353 binary; the option and footer layout is assumed from its other dialogs. Claude asks it only where its auto-connect default is on.

### `claude.permission@2`

- **Agent:** Claude Code
- **Prompt:** Tool permission dialog ("Do you want to proceed?", "Do you want to make this edit…?")
- **Required evidence:** A "Do you want to …?" question row directly above (at most one blank row) a numbered option list with the ❯ pointer on one option, option 1 "Yes…", last option "No…"; an "Esc to cancel" footer within two blank rows; the footer is the last content on the screen (primary or alternate). (@2) Or the same question and options without any pointer, a "Send or clear your message to answer" footer, and directly below it the composer frame holding a draft as the last content: the dialog is held until the draft is sent or cleared.
- **Languages:** en
- **Positive fixtures:** `claude-code-permission` (100x30, captured, v2.1.353); `claude-code-permission-held` (100x30, captured, v2.1.353); `wd-claude-permission-100x30` (100x30, synthetic); `wd-claude-permission-200x50` (200x50, synthetic); `wd-claude-permission-80x24` (80x24, synthetic); `wd-claude-permission-held-200x50` (200x50, synthetic); `wd-claude-permission-held-80x24` (80x24, synthetic)
- **Negative (pager):** `wd-shell-pager-claude-permission` (100x30, synthetic)
- **Negative (quoted):** `wd-claude-permission-held-quoted` (100x30, synthetic); `wd-claude-permission-quoted` (100x30, synthetic)
- **Negative (shell-cat):** `wd-claude-permission-shell-cat` (100x30, synthetic)
- **Negative (stale):** `wd-claude-permission-stale` (100x30, synthetic)
- **Known gaps:**
  - Boxed pre-2.0 dialogs without a footer are not matched.

### `claude.rate_limit@2`

- **Agent:** Claude Code
- **Prompt:** Usage-limit wait: the limit options dialog, or a "limit reached · resets <time>" result above an idle composer
- **Required evidence:** Either a selection dialog (pointer, numbered siblings, "Esc to cancel"/"Enter to confirm" footer as last content) whose heading names the limit; or a result row starting with ●, ⏺ or ∷ at column 0 naming the limit and its reset, as the last transcript row above the composer frame, which is the last content. The reset time is parsed when shown as a clock time.
- **Languages:** en
- **Positive fixtures:** `wd-claude-rate-limit-100x30` (100x30, synthetic); `wd-claude-rate-limit-200x50` (200x50, synthetic); `wd-claude-rate-limit-80x24` (80x24, synthetic); `wd-claude-rate-limit-result-100x30` (100x30, synthetic)
- **Negative (quoted):** `wd-claude-rate-limit-quoted` (100x30, synthetic)
- **Negative (shell-cat):** `wd-claude-rate-limit-shell-cat` (100x30, synthetic)
- **Negative (stale):** `wd-claude-rate-limit-stale` (100x30, synthetic)
- **Known gaps:**
  - A reset shown with a date ("resets Dec 16, 3pm") is matched but retry_at is left empty.
  - An API 429 retried automatically is reported by claude.api_retry as connection_problem.
  - No live capture yet: fixtures are synthetic.

### `claude.choice@2`

- **Agent:** Claude Code
- **Prompt:** Any other selection dialog (AskUserQuestion, plan approval, first-run pickers); a Yes/No pair is a confirmation
- **Required evidence:** A numbered option list (descriptions allowed between options) with the ❯ pointer on exactly one option; an "Esc to cancel", "Enter to confirm" or "Enter to select" footer within two blank rows; the footer is the last content on the screen. (@2) Or the same list without any pointer, held above a composer draft as in claude.permission; or the row "Claude has a question for you. It shows once you send or clear what you're typing." directly above a composer frame holding a draft.
- **Languages:** en
- **Positive fixtures:** `claude-code-plan` (100x30, captured, v2.1.353); `claude-code-plan-held` (100x30, captured, v2.1.353); `claude-code-question` (100x30, captured, v2.1.353); `claude-code-question-held` (100x30, captured, v2.1.353); `claude-code-question-multi` (100x30, captured, v2.1.353); `wd-claude-choice-100x30` (100x30, synthetic); `wd-claude-choice-200x50` (200x50, synthetic); `wd-claude-choice-80x24` (80x24, synthetic); `wd-claude-choice-confirmation-100x30` (100x30, synthetic)
- **Negative (quoted):** `wd-claude-choice-quoted` (100x30, synthetic)
- **Negative (shell-cat):** `wd-claude-choice-shell-cat` (100x30, synthetic)
- **Negative (stale):** `wd-claude-choice-stale` (100x30, synthetic)
- **Known gaps:**
  - Plan approval is reported as choice, not plan_approval.
  - Unnumbered pickers (checkbox lists without 1., 2.) are not matched, nor is a multi-select question while the pointer is on its Submit row.

### `claude.login_required@2`

- **Agent:** Claude Code
- **Prompt:** Turn ended with "Login expired · Please run /login" (or invalid API key / not logged in)
- **Required evidence:** A result row starting with ● or ⏺ at column 0 that ends in "run /login" and names a login failure, or (@2) a notice row starting with ∷ that begins "Please run /login", as the last transcript row (an elapsed-time row may follow) directly above the empty composer frame (its "Once fixed, send a message" hint counts as empty), which is the last content on the screen.
- **Languages:** en
- **Positive fixtures:** `claude-code-login-required` (100x30, captured, v2.1.353); `claude-code-turn` (100x30, captured, v2.1.221); `wd-claude-login-200x50` (200x50, synthetic); `wd-claude-login-80x24` (80x24, synthetic)
- **Negative (quoted):** `wd-claude-login-quoted` (100x30, synthetic)
- **Negative (shell-cat):** `wd-claude-login-shell-cat` (100x30, synthetic)
- **Negative (stale):** `wd-claude-login-stale` (100x30, synthetic)
- **Known gaps:**
  - The /login method picker is reported by claude.choice, not as sign-in.
  - An assistant reply consisting of exactly the login result line would be indistinguishable.

### `claude.api_retry@3`

- **Agent:** Claude Code
- **Prompt:** API error retry countdown ("API Error … · Retrying in N seconds… (attempt X/Y)"); the final attempt is retries exhausted
- **Required evidence:** A ⎿ status row reading "Retrying in … (attempt X/Y)" directly under the live activity row (spinner glyph and "esc to interrupt"), as the last transcript rows above the empty composer frame, which is the last content on the screen. The countdown is parsed. (@2) X ≥ Y, the final attempt, is reported as retries exhausted. (@3, 2.1.353) Or the live activity row itself reading "… · retrying in N · attempt X/Y", wrapped or not, above an empty composer whose footer says "esc to interrupt"; or, once Claude gave up, a "∷ API Error…" row above a composer showing "Send a message to try again", reported as retries exhausted.
- **Languages:** en
- **Positive fixtures:** `claude-code-api-gave-up` (100x30, captured, v2.1.353); `claude-code-api-retry` (100x30, captured, v2.1.353); `wd-claude-api-retry-100x30` (100x30, synthetic); `wd-claude-api-retry-200x50` (200x50, synthetic); `wd-claude-api-retry-80x24` (80x24, synthetic); `wd-claude-api-retry-final-100x30` (100x30, synthetic); `wd-claude-api-retry-inline-200x50` (200x50, synthetic); `wd-claude-api-retry-inline-80x24` (80x24, synthetic)
- **Negative (quoted):** `wd-claude-api-retry-quoted` (100x30, synthetic)
- **Negative (shell-cat):** `wd-claude-api-retry-shell-cat` (100x30, synthetic)
- **Negative (stale):** `wd-claude-api-retry-stale` (100x30, synthetic)
- **Known gaps:**
  - The ⎿ form predates 2.1.353 and has only synthetic fixtures.
  - An API error Claude does not retry leaves the same give-up screen and is reported the same way.

### `claude.signature@1`

- **Agent:** Claude Code
- **Prompt:** The screen belongs to Claude Code
- **Required evidence:** The empty composer frame (rule, ❯, rule, indented footer) is the last content, or a Claude Code blocker rule matches. The "Claude Code vX" banner supplies the version but never establishes the agent on its own.
- **Languages:** en
- **Screens it must recognise:** `claude-code-api-gave-up` (100x30, captured, v2.1.353); `claude-code-api-retry` (100x30, captured, v2.1.353); `claude-code-hidden-characters` (100x30, captured, v2.1.353); `claude-code-login-required` (100x30, captured, v2.1.353); `claude-code-permission` (100x30, captured, v2.1.353); `claude-code-permission-held` (100x30, captured, v2.1.353); `claude-code-plan` (100x30, captured, v2.1.353); `claude-code-plan-held` (100x30, captured, v2.1.353); `claude-code-question` (100x30, captured, v2.1.353); `claude-code-question-held` (100x30, captured, v2.1.353); `claude-code-question-multi` (100x30, captured, v2.1.353); `claude-code-remote-control-prompt` (100x30, captured, v2.1.353); `claude-code-resize-alt-screen` (100x30, captured, v2.1.221); `claude-code-startup` (100x30, captured, v2.1.221); `claude-code-trust-prompt` (100x30, captured, version not recorded); `claude-code-trust-prompt-this-folder` (100x30, captured, v2.1.353); `claude-code-trust-prompt-unnumbered` (100x30, captured, v2.1.346); `claude-code-turn` (100x30, captured, v2.1.221); `wd-claude-api-retry-100x30` (100x30, synthetic); `wd-claude-api-retry-200x50` (200x50, synthetic); `wd-claude-api-retry-80x24` (80x24, synthetic); `wd-claude-api-retry-final-100x30` (100x30, synthetic); `wd-claude-api-retry-inline-200x50` (200x50, synthetic); `wd-claude-api-retry-inline-80x24` (80x24, synthetic); `wd-claude-api-retry-quoted` (100x30, synthetic); `wd-claude-api-retry-stale` (100x30, synthetic); `wd-claude-choice-100x30` (100x30, synthetic); `wd-claude-choice-200x50` (200x50, synthetic); `wd-claude-choice-80x24` (80x24, synthetic); `wd-claude-choice-confirmation-100x30` (100x30, synthetic); `wd-claude-choice-quoted` (100x30, synthetic); `wd-claude-choice-stale` (100x30, synthetic); `wd-claude-login-200x50` (200x50, synthetic); `wd-claude-login-80x24` (80x24, synthetic); `wd-claude-login-quoted` (100x30, synthetic); `wd-claude-login-stale` (100x30, synthetic); `wd-claude-permission-100x30` (100x30, synthetic); `wd-claude-permission-200x50` (200x50, synthetic); `wd-claude-permission-80x24` (80x24, synthetic); `wd-claude-permission-held-200x50` (200x50, synthetic); `wd-claude-permission-held-80x24` (80x24, synthetic); `wd-claude-permission-quoted` (100x30, synthetic); `wd-claude-permission-stale` (100x30, synthetic); `wd-claude-rate-limit-100x30` (100x30, synthetic); `wd-claude-rate-limit-200x50` (200x50, synthetic); `wd-claude-rate-limit-80x24` (80x24, synthetic); `wd-claude-rate-limit-quoted` (100x30, synthetic); `wd-claude-rate-limit-result-100x30` (100x30, synthetic); `wd-claude-rate-limit-stale` (100x30, synthetic); `wd-claude-remote-control-100x30` (100x30, synthetic); `wd-claude-remote-control-200x50` (200x50, synthetic); `wd-claude-remote-control-80x24` (80x24, synthetic); `wd-claude-remote-control-quoted` (100x30, synthetic); `wd-claude-remote-control-stale` (100x30, synthetic); `wd-claude-spinner` (100x30, synthetic); `wd-claude-trust-100x30` (100x30, synthetic); `wd-claude-trust-200x50` (200x50, synthetic); `wd-claude-trust-80x24` (80x24, synthetic); `wd-claude-trust-quoted` (100x30, synthetic); `wd-claude-trust-stale` (100x30, synthetic); `wd-claude-trust-this-folder-80x24` (80x24, synthetic); `wd-claude-trust-this-folder-quoted` (100x30, synthetic); `wd-claude-trust-this-folder-stale` (100x30, synthetic)
- **Known gaps:**
  - A composer holding a draft is recognised only under a held dialog.
  - The "Try …" suggestion in a new session's composer is read as a draft.

### `codex.sign_in@1`

- **Agent:** Codex
- **Prompt:** Sign-in screen: the sign-in method picker, or "Finish signing in via your browser"
- **Required evidence:** Primary screen; either a numbered option list with the › pointer on one option and a "Sign in with …" option, with a "Press enter to continue" footer as the last content; or the "Finish signing in via your browser" heading with "Press esc to cancel" as the last content on the screen.
- **Languages:** en
- **Positive fixtures:** `codex-startup` (100x30, captured, version not recorded); `wd-codex-sign-in-100x30` (100x30, synthetic); `wd-codex-sign-in-200x50` (200x50, synthetic); `wd-codex-sign-in-80x24` (80x24, synthetic)
- **Negative (quoted):** `wd-codex-sign-in-quoted` (100x30, synthetic)
- **Negative (shell-cat):** `wd-codex-sign-in-shell-cat` (100x30, synthetic)
- **Negative (stale):** `wd-codex-sign-in-stale` (100x30, synthetic)
- **Known gaps:**
  - The device-code screen is not matched.
  - The captured browser-wait screen did not record the Codex version.

### `codex.project_trust@2`

- **Agent:** Codex
- **Prompt:** Startup project-trust prompt ("Do you trust the contents of this directory?", or from 0.177.3 "Folder access / Trust this folder?")
- **Required evidence:** A numbered option list with the › pointer on one option and a footer within two blank rows as the last content on the screen; either (@1 wording, primary screen only) option 1 "Yes…", a heading about trusting the directory within ten rows above and a "Press enter to continue" footer; or (@2, 0.177.3, primary or alternate screen) option 1 "Trust and continue", a "Trust this folder?" row within ten rows above and an "enter continue" footer.
- **Languages:** en
- **Positive fixtures:** `codex-trust-prompt-no-update-check` (100x30, captured, v0.177.3); `wd-codex-trust-100x30` (100x30, synthetic); `wd-codex-trust-200x50` (200x50, synthetic); `wd-codex-trust-80x24` (80x24, synthetic); `wd-codex-trust-folder-access-80x24` (80x24, synthetic)
- **Negative (quoted):** `wd-codex-trust-quoted` (100x30, synthetic)
- **Negative (shell-cat):** `wd-codex-trust-shell-cat` (100x30, synthetic)
- **Negative (stale):** `wd-codex-trust-stale` (100x30, synthetic)
- **Known gaps:**
  - The @1 wording has no live capture: its fixtures are synthetic.
  - Codex sessions that Latch hosts through its app-server do not show this dialog (W14 D8).
  - The dialog's OSC 7501 state report is not read (future work, docs/DECISION_SESSION_WATCHDOG.md).

### `codex.update_prompt@1`

- **Agent:** Codex
- **Prompt:** Startup update prompt ("Update available … 1. Update now 2. Skip 3. Skip until next version")
- **Required evidence:** Primary or alternate screen; a numbered option list with the › pointer on one option, option 1 "Update now…" and an option "Skip…"; an "Update available" heading within six rows above; an "enter continue" footer that also offers "esc skip", within two blank rows, as the last content on the screen.
- **Languages:** en
- **Positive fixtures:** `codex-update-prompt` (100x30, captured, v0.177.3); `wd-codex-update-200x50` (200x50, synthetic); `wd-codex-update-80x24` (80x24, synthetic)
- **Negative (quoted):** `wd-codex-update-quoted` (100x30, synthetic)
- **Negative (shell-cat):** `wd-codex-update-shell-cat` (100x30, synthetic)
- **Negative (stale):** `wd-codex-update-stale` (100x30, synthetic)
- **Known gaps:**
  - Captured from 0.177.3 only; other update screens (a failed or running update) are not matched.

### `codex.approval@1`

- **Agent:** Codex
- **Prompt:** Approval prompt ("Would you like to run the following command?", edits, permissions)
- **Required evidence:** A "Would you like to …?" question within twelve rows above a numbered option list with the › pointer on one option and option 1 "Yes…"; a "Press enter to confirm" footer within two blank rows as the last content on the screen.
- **Languages:** en
- **Positive fixtures:** `wd-codex-approval-100x30` (100x30, synthetic); `wd-codex-approval-200x50` (200x50, synthetic); `wd-codex-approval-80x24` (80x24, synthetic)
- **Negative (pager):** `wd-shell-pager-codex-approval` (100x30, synthetic)
- **Negative (quoted):** `wd-codex-approval-quoted` (100x30, synthetic)
- **Negative (shell-cat):** `wd-codex-approval-shell-cat` (100x30, synthetic)
- **Negative (stale):** `wd-codex-approval-stale` (100x30, synthetic)
- **Known gaps:**
  - MCP elicitation and request_user_input views are not matched.
  - No live capture yet: fixtures are synthetic.

### `codex.rate_limit@1`

- **Agent:** Codex
- **Prompt:** Usage limit reached ("■ You've hit your usage limit … try again in/at …")
- **Required evidence:** An error cell starting with ■ at column 0 (continuation rows indented) naming the usage limit, as the last history cell directly above the composer, whose indented footer ends the screen. "try again in …" and "try again at <time>" are parsed.
- **Languages:** en
- **Positive fixtures:** `wd-codex-rate-limit-100x30` (100x30, synthetic); `wd-codex-rate-limit-200x50` (200x50, synthetic); `wd-codex-rate-limit-80x24` (80x24, synthetic); `wd-codex-rate-limit-clock-200x50` (200x50, synthetic)
- **Negative (quoted):** `wd-codex-rate-limit-quoted` (100x30, synthetic)
- **Negative (shell-cat):** `wd-codex-rate-limit-shell-cat` (100x30, synthetic)
- **Negative (stale):** `wd-codex-rate-limit-stale` (100x30, synthetic)
- **Known gaps:**
  - A retry time shown with a date is matched but retry_at is left empty.
  - No live capture yet: fixtures are synthetic.

### `codex.stream_retry@2`

- **Agent:** Codex
- **Prompt:** Stream error retry banner ("Reconnecting… 2/5" in the live status row); the final attempt or the give-up error is retries exhausted
- **Required evidence:** The live status row (glyph, "Reconnecting"/"Retrying" with an N/M count, and "esc to interrupt"), optionally followed by indented └ detail rows, as the last history rows directly above the composer, whose indented footer ends the screen; N ≥ M is retries exhausted. Or (@2) an error cell starting with ■ at column 0 that ends with "exceeded retry limit, last status: <HTTP status>", as the last history cell directly above the composer: retries exhausted.
- **Languages:** en
- **Positive fixtures:** `wd-codex-stream-retry-100x30` (100x30, synthetic); `wd-codex-stream-retry-200x50` (200x50, synthetic); `wd-codex-stream-retry-80x24` (80x24, synthetic); `wd-codex-stream-retry-final-100x30` (100x30, synthetic); `wd-codex-stream-retry-gave-up-80x24` (80x24, synthetic)
- **Negative (quoted):** `wd-codex-stream-retry-quoted` (100x30, synthetic)
- **Negative (shell-cat):** `wd-codex-stream-retry-shell-cat` (100x30, synthetic)
- **Negative (stale):** `wd-codex-stream-retry-stale` (100x30, synthetic)
- **Known gaps:**
  - No live capture yet: fixtures are synthetic, and the final-attempt and give-up wording is unverified against a real agent.

### `codex.exit_error@1`

- **Agent:** Codex
- **Prompt:** Codex ended on an error and the shell prompt is back: its last history cell is an error (usage limit, retry limit, HTTP error status) or it printed a fatal "ERROR:" line
- **Required evidence:** Read once, when Codex leaves a shell session's foreground and output has settled; primary screen. The last content row is the shell prompt at column 0; above it only blank rows and Codex's exit summary ("Token usage:", "To continue this session") at column 0; above those, ending Codex's output, either an error cell starting with ■ at column 0 (continuation rows indented by two) or a one-row "ERROR: " line at column 0, with a blank row directly above. Classes: "usage limit" or HTTP 429 is rate_limit (rate_limited); "exceeded retry limit, last status: <HTTP status>" is retry_limit, another "unexpected status <code>" is api_error, and the ERROR row is fatal (connection_problem/retries_exhausted); HTTP 401 is auth (sign_in_required). Any other error cell (an interrupted turn) is not matched.
- **Languages:** en
- **Positive fixtures:** `wd-codex-exit-error-100x30` (100x30, synthetic); `wd-codex-exit-error-200x50` (200x50, synthetic); `wd-codex-exit-error-80x24` (80x24, synthetic); `wd-codex-exit-error-api-100x30` (100x30, synthetic); `wd-codex-exit-error-fatal-100x30` (100x30, synthetic)
- **Negative (quoted):** `wd-codex-exit-error-quoted` (100x30, synthetic)
- **Negative (shell-cat):** `wd-codex-exit-error-shell-cat` (100x30, synthetic)
- **Negative (stale):** `wd-codex-exit-error-stale` (100x30, synthetic)
- **Known gaps:**
  - No live capture of Codex ending: fixtures are synthetic, and the exit summary, the fatal ERROR line and the blank row above the error are the author's reading of Codex.
  - Not read when the whole session exits (the agent was the session's own process): the exit status covers that case.
  - A shell prompt of more than one row, or a fatal ERROR message wrapped onto more than one row, is not matched.

### `codex.signature@1`

- **Agent:** Codex
- **Prompt:** The screen belongs to Codex
- **Required evidence:** The composer with a Codex footer ("context left" or "? for shortcuts") ends the screen, or a Codex blocker rule matches. The ">_ OpenAI Codex (vX)" header supplies the version but never establishes the agent on its own.
- **Languages:** en
- **Screens it must recognise:** `codex-startup` (100x30, captured, version not recorded); `codex-trust-prompt-no-update-check` (100x30, captured, v0.177.3); `codex-update-prompt` (100x30, captured, v0.177.3); `wd-codex-approval-100x30` (100x30, synthetic); `wd-codex-approval-200x50` (200x50, synthetic); `wd-codex-approval-80x24` (80x24, synthetic); `wd-codex-approval-quoted` (100x30, synthetic); `wd-codex-approval-stale` (100x30, synthetic); `wd-codex-idle` (100x30, synthetic); `wd-codex-rate-limit-100x30` (100x30, synthetic); `wd-codex-rate-limit-200x50` (200x50, synthetic); `wd-codex-rate-limit-80x24` (80x24, synthetic); `wd-codex-rate-limit-clock-200x50` (200x50, synthetic); `wd-codex-rate-limit-quoted` (100x30, synthetic); `wd-codex-rate-limit-stale` (100x30, synthetic); `wd-codex-sign-in-100x30` (100x30, synthetic); `wd-codex-sign-in-200x50` (200x50, synthetic); `wd-codex-sign-in-80x24` (80x24, synthetic); `wd-codex-sign-in-quoted` (100x30, synthetic); `wd-codex-sign-in-stale` (100x30, synthetic); `wd-codex-spinner` (100x30, synthetic); `wd-codex-stream-retry-100x30` (100x30, synthetic); `wd-codex-stream-retry-200x50` (200x50, synthetic); `wd-codex-stream-retry-80x24` (80x24, synthetic); `wd-codex-stream-retry-final-100x30` (100x30, synthetic); `wd-codex-stream-retry-gave-up-80x24` (80x24, synthetic); `wd-codex-stream-retry-quoted` (100x30, synthetic); `wd-codex-stream-retry-stale` (100x30, synthetic); `wd-codex-trust-100x30` (100x30, synthetic); `wd-codex-trust-200x50` (200x50, synthetic); `wd-codex-trust-80x24` (80x24, synthetic); `wd-codex-trust-folder-access-80x24` (80x24, synthetic); `wd-codex-trust-quoted` (100x30, synthetic); `wd-codex-trust-stale` (100x30, synthetic); `wd-codex-update-200x50` (200x50, synthetic); `wd-codex-update-80x24` (80x24, synthetic); `wd-codex-update-quoted` (100x30, synthetic); `wd-codex-update-stale` (100x30, synthetic)
- **Known gaps:** none recorded

## Shared negatives

Evaluated against every rule of both agents; no rule may match.

- `alternate-screen-enter-exit` (100x30, captured) — pager
- `bracketed-paste` (100x30, captured) — idle-shell
- `claude-code-hidden-characters` (100x30, captured, v2.1.353) — idle-agent, Claude Code screen
- `claude-code-resize-alt-screen` (100x30, captured, v2.1.221) — idle-agent, Claude Code screen
- `claude-code-startup` (100x30, captured, v2.1.221) — idle-agent, Claude Code screen
- `cursor-rewrite-progress` (100x30, captured) — spinner
- `high-rate-output` (100x30, captured) — shell-output
- `resize-midstream` (100x30, captured) — pager
- `unicode-wide-combining-emoji` (100x30, captured) — shell-output
- `wd-claude-spinner` (100x30, synthetic) — spinner, Claude Code screen
- `wd-codex-idle` (100x30, synthetic) — idle-agent, Codex screen
- `wd-codex-spinner` (100x30, synthetic) — spinner, Codex screen
- `wd-shell-idle` (100x30, synthetic) — idle-shell
- `wd-shell-quiet-build` (100x30, synthetic) — quiet-build

## Live captures still needed

These prompts have no positive fixture recorded from a live agent. Record each on a machine where the agent is installed (`scripts/capture-vt.py <case>`), record the agent version in its meta.json, and replace the synthetic positives' expectations only if the live screen differs.

- `claude.rate_limit` — Claude Code: Usage-limit wait: the limit options dialog, or a "limit reached · resets <time>" result above an idle composer
- `codex.approval` — Codex: Approval prompt ("Would you like to run the following command?", edits, permissions)
- `codex.rate_limit` — Codex: Usage limit reached ("■ You've hit your usage limit … try again in/at …")
- `codex.stream_retry` — Codex: Stream error retry banner ("Reconnecting… 2/5" in the live status row); the final attempt or the give-up error is retries exhausted
- `codex.exit_error` — Codex: Codex ended on an error and the shell prompt is back: its last history cell is an error (usage limit, retry limit, HTTP error status) or it printed a fatal "ERROR:" line
- Re-record with the agent version: `claude-code-trust-prompt`, `codex-startup`
