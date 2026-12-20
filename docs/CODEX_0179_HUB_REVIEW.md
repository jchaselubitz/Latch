# Codex 0.179.0 in Conversation Hub

2026-12-20 · Overlord objective `coo:1567.dn2s`

Keep Latch’s host-owned queue and source receipts. Trial native resume replay as a supplementary feed on a version-qualified host, with rollout recovery retained for gaps. Add bounded turn metadata and an explicit conversation-scoped MCP approval option in separate follow-ups. The 0.179.0 probe found no usage or ordering regression.

## Evidence and scope

The live spike ran on macOS with the installed `codex-cli 0.179.0`, the local Latch debug build, a fresh Latch and Codex home, the real hosted TUI and private app-server, and the real loopback Hub gateway. An experimental JSON-RPC client joined that same private server. A local mock Responses provider supplied ordered text and aggregate usage without account credentials. The app-server, queue, journal and Hub projection were live. The model output was synthetic. The Hub WebSocket and app-server subscriber were independently reconnected during the same running turn. The shipping observer continued its usual recovery path throughout.

The version-pinned schema came from `codex app-server generate-json-schema --experimental`. The [existing 0.179.0 qualification](../planning/codex-qualification/0.179.0.json) supplies earlier queue and launch coverage. The Overlord research at `planning/research/codex-0.179-orchestration-impact.md` in the sibling checkout supplies the native duplicate and post-drain replay evidence. This spike used unique native IDs to test mutation and compare the two lifecycles. [Codex 0.179.0 release](https://github.com/openai/codex/releases/tag/rust-v0.179.0)

## Queue and source confirmation

| Check | Native Codex | Latch Hub |
| --- | --- | --- |
| Hold and ordering | While a terminal turn was streaming, added A, B and C. After editing A and deleting C, list returned A then B. Both waited for turn completion, then took separate turns in that order. | Submitted a keep and a withdraw item during the same active turn. Replaying the keep operation returned the same Hub item ID. The keep item took one fresh turn. In the mixed-writer probe, native A and B ran ahead of the earlier Hub keep item. |
| Edit, delete and withdraw | `thread/queue/update` changed A’s text in place and preserved its ID and original client message ID. `thread/queue/delete` removed C. Neither the old text nor C reached the transcript. Deletion operates on a pending native submission. | The Hub exposes withdrawal of the held row by Hub item ID. Its journal recorded `Held → Withdrawn` and the withdrawn text never reached Codex. The Hub has no in-place edit or reorder RPC for held messages. |
| Source confirmation | A and B’s completed user items carried the corresponding `clientId` and actual source item ID. The queue-add response is a receipt for admission. Queue disappearance alone gives no proof of transcript delivery. | The journal recorded `Held → HandoffPending → Delivered` with the exact Codex user item ID. The host joins the `turn/start` acknowledgement to the fresh turn’s source user item. Explicit Steer keeps its separate expected-turn check and can still be uncertain. |

**Keep the Latch queue on qualified versions. Skip native enqueue as a replacement.** The 0.179.0 experimental surface includes add, list, update, delete, reorder and start, plus a thread-scoped changed notification. Native idle waiting is real and is already available through Latch’s host-owned release path. Running both schedulers sacrifices a single ordering boundary. The earlier Overlord probe saw three turns from three submissions with the same client message ID, including one after drain. A caller cannot safely replay an ambiguous native add. Latch must continue to own authorization, idempotent admission, withdrawal and receipt state. [Tagged queue wire types](https://github.com/openai/codex/blob/rust-v0.179.0/codex-rs/app-server-protocol/src/protocol/v2/thread.rs)

**Adopt client message IDs for correlation in a follow-up, initially on verified 0.179.0.** The public `thread/queue/add`, `turn/start` and `turn/steer` params expose `clientUserMessageId`. The source item can echo it as `clientId`. Turns expose a nullable `clientTurnId` on output, while those request schemas have no `clientTurnId` input. Use a host-generated, opaque ID for the user message, keep the exact fresh turn and source item proof, and qualify the echo independently for ordinary Send, Queue and Steer. Strip or ignore unknown, missing or ambiguous echoes. Keep uncertainty for Steer until it has a proven source join. This is supplementary correlation and gives no resend guarantee.

## Running-turn recovery

A new subscriber resumed the active root using `thread/resume {threadId, excludeTurns:true}`. It received one unfinished `item/started` for the same assistant item ID, with text `FIRST `. After release it received the live delta `SECOND` and one completion with `FIRST SECOND`. The simultaneous Hub reconnect retained the active turn ID and queue controls. This proves app-server replay can recover the in-flight prefix in this hosted case. Replacing the observer’s rollout read with replay or changing the shipped Hub projection would require implementation and additional validation. [Tagged app-server replay rules](https://github.com/openai/codex/blob/rust-v0.179.0/codex-rs/app-server/README.md#rejoining-a-running-thread)

| Payload in the paused two-turn sample | Bytes |
| --- | ---: |
| Resume response with `excludeTurns:true` | 4,355 |
| One replayed start with the prefix | 385 |
| Resume response with a `notLoaded` initial turn page | 6,404 |
| `thread/turns/list` with `itemsView:"notLoaded"` | 789 |
| One `thread/items/list` page | 1,261 |
| `thread/read` including turns | 3,026 |
| Rollout on disk at the measurement point | 44,255 |
| Rollout records in broad event/usage/compaction categories before Latch’s inner allowlist | 8,956 |

RPC sizes count compact JSON bodies including the RPC envelope and exclude framing. Disk sizes include JSONL line terminators. The rollout figures describe the available file and a broad filtered prefix. The observer normally reads a suffix, then applies its narrower allowlist, so the table is a size reference rather than a measured saving over current catch-up. In this small sample full thread read was smaller than resume plus replay, but full read does not subscribe or provide the replay guarantee.

A headers-before/read-items/resume/headers-after check returned the same non-null persisted `itemsRevision` across the reads and resume. It changed once the queued turns completed. Use equality only for completed cached items with matching ordered turn IDs and output options. Always refresh headers and cursors. Keep warm in-flight state independent of the persisted revision. Treat replayed starts as upserts keyed by thread, turn and item, accept completion without a start, and take final item content as authoritative. Replayed activity never authorizes or resolves a live approval.

**Defer removing rollout recovery.** Pilot replay and revision reuse behind the exact 0.179.0 host capability initially. Verify lost completions, live commands, approval ownership, subagents, cold restart and same-thread resume before widening the gate. Retain fallback for missing or changed revisions, unsupported RPCs and replay gaps. The current observer already sends an excluded-turns resume to subscribe. Its recovery still reads the rollout and its activity view does not publish assistant delta text.

**Defer `thread/items/read` hydration.** With optional `deferImages` and `deferOutput`, the RPC can omit eligible saved content and return references. Before enabling for 0.179.0, verify that authorized lazy reads survive pagination and reconnect, and that large images and command output reduce actual Hub traffic. Keep existing attachment authorization and never publish raw filesystem paths or model-provider references to the phone. Also keep Latch’s journal order. The upstream `turn/steer` recency update is suitable for a separate thread-list integration and has no bearing on the current turn or delivery order.

## Usage and deltas

The mock emitted two assistant deltas in order without `sequence_number` or per-item token usage. A continuous app-server subscriber saw `FIRST ` followed by `SECOND` with the same item ID. The resumed subscriber got the replayed prefix followed by the second delta and the identical final item. Codex’s completed journal items had null `contentTokenCount`. The Hub consumes the completed item in journal order and does not assemble these stream deltas.

The early Hub state showed 50 context tokens of 950 (5%). Later `thread/tokenUsage/updated` had 70 last-response tokens and 330 cumulative tokens. The Hub showed 70 of 950 (7%), preserving its last-response context semantics. No runtime fix or regression filing was indicated by this run. Keep aggregate usage and completed-item ordering on existing qualified versions without a new feature gate. [Latch observer allowlist](../crates/latch/src/observer/codex.rs) · [Usage and item projection](../crates/latch/src/conversation/connectors/jsonl/codex.rs)

## Activity and approval additions

Start with optional fields behind the exact verified 0.179.0 experimental schema and field-presence checks. Use `thread/turns/list` summary views for bounded metadata and `thread/metadata/list` for per-turn continuations. Merge entries by source item and turn and preserve first-seen order. Missing, unavailable or unknown metadata leaves the existing Hub projection usable.

| Provider metadata | Recommended Hub projection |
| --- | --- |
| `fileEdits` | Reuse file-change rows with safe workspace-relative display paths, added and removed counts, and rename destination when safe. Treat `cwd` as host-side context. Merge with live patch rows by source item. |
| `mcpToolCall`, `toolCard` | Reuse the MCP activity row and add bounded display title, source server and tool, and safe card kind or status. Link to a separately authorized detail view where supported. Omit raw arguments, resource URLs and unrecognized card payloads. |
| `steer`, `steerInlineImage` | Mark the source as steering on the existing turn. Preserve safe text and attachment order via `contentIndex`. Treat optional `clientId` as correlation. Render inline images only through authorized attachment hydration. |
| `attachment`, `generatedImage` | Add safe name/type or generation status and an authorized preview handle. Keep raw paths and file IDs host-side. Defer raw previews until hydration is qualified. |

The initial slice can skip parallel rows for `command`, `reasoning`, `commentary`, `agent` and `webSearch`. They already have activity signals or lack a new UI requirement in this review. [Tagged metadata types](https://github.com/openai/codex/blob/rust-v0.179.0/codex-rs/app-server-protocol/src/protocol/v2/turn_metadata.rs)

**Adopt “Allow for this conversation” in a dedicated 0.179.0 follow-up.** In an eligible `mcpServer/elicitation/request` empty-form approval, require both `_meta.codex_approval_kind == "mcp_tool_call"` and the boolean `_meta.codex_conversation_grant == true` from the supervising connection. The tagged protocol carries scope in the elicitation metadata. The upstream client answers with `action:"accept", content:{}, _meta:{persist:"session"}`. The flag distinguishes a conversation grant from the warm session option on other requests. Show one explicit scope label and preserve fresh user choice and connection-bound request identity. Scope remains per eligible tool and provider identity. Durability across resume depends on Codex’s host-backed store and link, and grants do not follow forks. Validate this against a live eligible request, resume, fork, identity change and stale answer before exposing the new option. For sandbox retry approvals in 0.179, present the new command request independently and require its own answer. [Tagged MCP approval metadata](https://github.com/openai/codex/blob/rust-v0.179.0/codex-rs/protocol/src/mcp_approval_meta.rs) · [Tagged conversation grant tests](https://github.com/openai/codex/blob/rust-v0.179.0/codex-rs/core/tests/suite/mcp_conversation_approval_tests.rs)

## Proposed follow-up objectives

1. **Qualify Codex resume recovery and item caching.** Integrate replay as an upsert source, compare bytes with the actual rollout suffix across long threads, and verify completed history and live approval correctness across disconnects.
2. **Qualify Codex client message correlation.** Trace opaque IDs from host Send, Queue and explicit Steer through provider user rows, with equal-text, ambiguous acknowledgement and reconnect cases.
3. **Project Codex turn metadata and authorized previews.** Verify typed metadata, fallback, continuation, deduplication, attachment authorization and traffic before exposing reads to the Hub.
4. **Expose Codex conversation-scoped MCP approval.** Verify request metadata and exact response scope live, grant lifetime, independent sandbox retry approval and generation-bound stale-answer refusal.

This review changed documentation only. The existing qualification and launch work from `coo:1567.t7pc` supplies the 0.179.0 host queue gate. This objective made no contract or runtime changes and performed no deployment.

## Local implementation evidence, 2026-12-20

The hosted 0.179.0 observer now requests experimental `thread/metadata/list` after root bootstrap and on root turn completion. It uses a separate read connection, follows empty pages, and stops on a repeated cursor, 16 pages of 32 records, or a five-second fetch budget. A full refresh queue can drop a refresh. Reconnecting requests the recent thread window again. Other versions keep their normal observation path. The current connector labels steering parts without copying their input. It uses source keys for live file and MCP joins and suppresses repeated metadata. Late facts appear in journal order.

A client with an active Files interaction can call `currentFilePreview(rootID:sessionID:item:)` on a file change or attachment notice. The Files preview query uses the paired device's granted root ID and `path=codex:<session ID>:<derived item ID>`. The host checks the full locator in a private per-session index and opens the current file under the grant. An evicted slot, missing absolute path or wrong root fails closed. The file may have changed since the turn. This provides bounded text and a binary indicator. In LatchMobile, choose **Preview files** from the chat composer menu, select a shared folder and open a file. The menu requires a file-capable connector, a host advertising Files and a candidate in the loaded transcript. The preview does not fetch inline image bytes, deferred command output or historical file snapshots.

A read-only local 0.179.0 app-server probe returned 1,328 bytes for one summary turn and 305,774 for the same full turn (JSON-RPC lines). The metadata list returned 110 bytes and no records on that thread. The synthetic continuation regression reduced a 49,294-byte steering entry to a 219-byte journal line. These measurements cover provider responses and the projection fixture. End-to-end phone traffic on a populated metadata thread remains unmeasured.

## Saved previews and measured Hub traffic

The Mac serves saved previews for hosted Codex CLI 0.179.0. **Preview saved content** uses the derived notice ID in `GET /v2/sessions/{id}/conversation/preview?itemId=`. A current paired Observe grant is checked before work and checked again before the response, using the same grant revision. The host resolves the whole ID against a private, bounded per-session index and checks the current thread binding both times. The request names only the Latch session and derived notice. A stale, evicted, missing or unsupported reference returns 404. Authorization failure returns 403.

For eligible completed commands, the host first verifies the exact saved turn and item with `thread/items/read` and requests successful command output on demand. The response preserves line breaks, redacts recognizable credential strings, control-bearing lines and path-bearing tokens, and returns at most 4,096 UTF-8 bytes. For a saved inline PNG, the same deferred item read verifies the exact image index and yields the host-only reference for `thread/images/read`. The Mac only accepts inline PNG data with at most 360 KiB and 4,194,304 pixels, and strips ancillary metadata except transparency before returning it. Preview bodies use `Cache-Control: no-store`. The app holds them in view memory and clears them when the link, conversation generation or view is no longer current. Generated images, other image formats, file-backed historical reads and failed command output have no historical preview. There is no persistent preview body cache.

**Preview current files** keeps the existing shared-text or binary indicator. A conversation locator also requires an existing Latch session. Each read revalidates the device's Control grant, shared root and file. The file opened is the version on disk at read time.

### Same-thread measurement on macOS

The live hosted Codex process ran 26 turns against a disposable loopback Responses fixture. The sample turn attached two identical 192 × 192 PNGs in distinct input positions and ran a real shell command with 63,065 bytes of saved output. Two loopback Hub gateways projected the same recorded journal prefix and completed-turn suffix into independent Hub stores. The baseline used the same build with historical notices disabled in its copied session binding. The enabled gateway followed the live journal. Counts are actual JSON payload bytes, excluding HTTP and WebSocket framing.

| Hub payload | Baseline | Preview-enabled | Change |
| --- | ---: | ---: | ---: |
| Full snapshot after the sample turn | 42,025 | 42,708 | +683 |
| All captured updates for the sample turn | 2,651 | 3,569 | +918 |
| One inline PNG preview, on demand | — | 147,876 | |
| Redacted command output preview, on demand | — | 4,275 | |

Codex returned 364,386 bytes over three single-item pages with full payloads and 2,915 bytes with both deferrals, a reduction of 99.2%. Both passes returned the same three item IDs in the same order. A fresh private app-server connection hydrated both image positions and the command. Each native image response was 147,894 bytes. The native command response was 66,963 bytes. A wrong image source key was rejected and a missing item ID returned an empty list. The live Hub refused an unknown handle with 404 and the same valid handle after pairing revocation with 403. The two identical images became distinct notices. A Hub reconnect yielded all three saved-content IDs once each, and a state-only reconnect recovered the same IDs in two-item history pages. After stopping Latch and its app-server, an exact-thread cold resume projected all three saved previews again from the persisted root completions. Their new Latch session IDs resolved, and an original handle was refused in the new session.

The local generated-image fixture produced no persisted generated image item to hydrate. Generated-image history stays outside the qualified preview surface.

The measured provider-page reduction did not translate into a Hub traffic saving. The existing Hub projection keeps image bytes and command output out of snapshots and updates. Only the added notices travel until a preview is opened. Deferred provider reads remain scoped to explicit preview requests.
