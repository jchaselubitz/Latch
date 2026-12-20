# Codex MCP conversation approvals

## Qualification evidence from 2026-12-20

The production grant gate remains closed for every host version. Queue qualification is independent of conversation grants. The follow-up (COO-1570.awg5) ran native arm64 app servers on macOS with a fresh `CODEX_HOME` per version, file-based credentials and apps enabled. No disposable linked app or test identity was available.

| Codex | `initialize` | `account/read` | `app/list` | `mcpServerStatus/list` |
| --- | --- | --- | --- | --- |
| 0.177.3 | Succeeded | No account | 0 rows, no cursor | 0 rows, no cursor |
| 0.178.0 | Succeeded | No account | 0 rows, no cursor | 0 rows, no cursor |
| 0.179.0 | Succeeded | No account | 0 rows, no cursor | 0 rows, no cursor |

| Case | Evidence and remaining checks |
| --- | --- |
| Eligible request and exact reply | The existing Rust mapping fixture uses an explicit boolean grant on a `codex_apps` empty form with a named connector and tool and session persistence offered. The test-only qualification path expects `{"action":"accept","content":{},"_meta":{"persist":"session"}}`. Live eligibility and dispatch on the supervising socket remain unverified. |
| Older hosts and ineligible requests | The production mapper disables the conversation option for all versions. Its fixture covers false and string-valued grant flags, wrong approval kind or server, missing session persistence, browser-use and forms with input. Linked-provider behavior on 0.177.3 and 0.178.0 remains unverified. |
| One-time choice and tool isolation | The mapping fixture expects `{"action":"accept","content":{}}` for one-time acceptance. A repeat prompt after this choice and fresh approval for another tool remain unverified against a linked app. |
| Cold resume, fork and identity changes | Still unverified with a linked app. This includes changing the link or approver while an approval is pending. The fixture checks that a new request rejects the prior Latch selection, even with the same provider RPC ID. |
| Stale answers and sandbox retry | Real Codex 0.179.0 used a loopback Responses stand-in to run a harmless file write under read-only permissions. After the initial session approval and sandbox denial, Codex asked again on the same command item with distinct RPC and approval IDs and fresh Accept and Cancel choices. A reply to the first RPC had no effect during a one-second observation. Cancel on the second RPC completed the turn without creating the file. Latch's socket fixture covers stale selections with a reused RPC ID. Live terminal resolution and reconnect with a pending linked MCP grant remain unverified. |

On macOS, 21 Latch Codex observer tests passed with one rollout measurement ignored. The separate Hub test passed and confirmed that Observe cannot submit an answer and Interact can submit one with a deduplicated operation receipt.

The tagged Core tests inject a host store and mock calendar to exercise persistence. The store used by a Latch-supervised app-server still needs live verification. [Codex 0.179.0 Core tests](https://github.com/openai/codex/blob/rust-v0.179.0/codex-rs/core/tests/suite/mcp_conversation_approval_tests.rs)

## Live gate for each host version

Use a disposable linked app with a harmless approval-required tool and two test identities. Capture only redacted metadata and callback outcomes. Resolve the Hub request through an Interact grant.

1. On the supervising socket confirm a codex_apps empty form, connector and tool names, codex_approval_kind=mcp_tool_call, boolean codex_conversation_grant=true and session persistence offered. Check one-time acceptance prompts again.
2. Select **Allow for this conversation** explicitly. Verify the outgoing result equals `{"action":"accept","content":{},"_meta":{"persist":"session"}}`. Expect no repeat prompt for the same tool and identity after a cold resume of that thread. Check a different tool still asks.
3. Fork the parent and expect a new prompt. Change link or approver and expect a new prompt, including when identity changes during a pending approval. Verify no grant is transferred.
4. Resolve at the terminal or reconnect, then replay an old selection. Expect no outgoing reply even with a reused RPC ID. Trigger an outside-sandbox retry and confirm a separate fresh choice is required.

Only qualify versions with all observations recorded. Keep persistence provider-owned. Latch stores no reusable authorization.
