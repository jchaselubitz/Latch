# Codex MCP conversation approvals

## Qualification on 2026-12-20

The production gate is closed. The queue list covers 0.177.3, 0.178.0 and 0.179.0. None has a verified Latch conversation grant lifetime. Only 0.179.0 was probed here. Its generated app-server types permit form response metadata. With a disposable CODEX_HOME, initialize succeeded and both mcpServerStatus/list and app/list returned empty data with no next cursor. This provided no eligible linked tool.

The [tagged Core suite](https://github.com/openai/codex/blob/rust-v0.179.0/codex-rs/core/tests/suite/mcp_conversation_approval_tests.rs) injects a host store and mock calendar. It distinguishes a warm approval without a link from a grant restored by that store. This is upstream test design, not evidence that the Latch app-server has the same store.

## Live gate for each host version

Use a disposable linked app with a harmless approval-required tool and two test identities. Capture only redacted metadata and callback outcomes.

1. On the supervising socket confirm a codex_apps empty form, connector and tool names, codex_approval_kind=mcp_tool_call, boolean codex_conversation_grant=true and session persistence offered. Check one-time acceptance prompts again.
2. Select **Allow for this conversation** explicitly. Verify the outgoing result equals `{"action":"accept","content":{},"_meta":{"persist":"session"}}`. Expect no repeat prompt for the same tool and identity after a cold resume of that thread. Check a different tool still asks.
3. Fork the parent and expect a new prompt. Change link or approver and expect a new prompt, including when identity changes during a pending approval. Verify no grant is transferred.
4. Resolve at the terminal or reconnect, then replay an old selection. Expect no outgoing reply even with a reused RPC ID. Trigger an outside-sandbox retry and confirm a separate fresh choice is required.

Only qualify versions with all observations recorded. Keep persistence provider-owned. Latch stores no reusable authorization.
