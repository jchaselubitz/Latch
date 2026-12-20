# Decision: wake alerts are notices, not user messages

Status: accepted, 2026-12-20 (coo:1570.619k). Adopts Overlord
[ADR 0191](https://github.com/cooperativ-labs/Overlord/blob/main/contract/decisions/0191-inbox-alert-marker.md)
(coo:1566.eefn).

## Context

Overlord wakes an idle coordinator by sending a fixed prompt through the
Conversation Hub with `send_message`. Claude and Codex record it as a user
prompt, so the phone showed it as something the person wrote. Claude's
transcript names the sender of a prompt, but Codex's does not, and neither can
separate an alert from another message Latch typed into the terminal.

## Decision

The Hub decides, once, which prompts are alerts. It gives them the internal role
`Wake`, and the gateway reports them as a `notice` item with `noticeKind`
`wake_alert`. No client ever receives a third message role, and apps released
before this change already draw a notice.

A prompt is an alert when the first rule that applies says so:

1. **Admission.** The send that produced it was admitted as an alert. A client
   on this Mac declares that with `"origin": "wake_alert"` on `send_message`.
   An operation id starting `overlord-inbox-` with an exact alert text counts
   the same, because released Overlord builds send that and no `origin`.
   A paired device is never admitted, whatever it sends: its messages are its
   user's.
2. **Receipts.** Any other send through Latch is a person's message, even with
   the same words. So is a prompt that arrived while the Hub was keeping
   receipts and that matches none: someone typed it at the terminal.
3. **Text.** A prompt older than the Hub's receipts is an alert only if its
   whole text is one that ADR 0191 lists. This covers chats resumed in a new
   session, a lost cache, and caches written before this change.

Receipts reach back to the start of the operation epoch, at most 24 hours. Rows
already settled as a person's keep that label after their receipt expires.

The list lives in `crates/latch/src/conversation/wake.rs` and is tested with
ADR 0191's strings. It is a constant, not an Overlord dependency. A new alert
variant changes ADR 0191 and that file together; an alert sent with `origin`
is recognised before that, except in old history.

An alert waiting in the agent's queue is not shown until it is released, and one
the agent refused is not shown at all.

## Limits

- In history older than the receipts, a person's message that is exactly one
  whole alert text is shown as an alert. Nothing in a Codex rollout can tell
  them apart. In a Claude transcript the sender is no proof either: without its
  bridge, Latch types alerts into the terminal and Claude records them as typed.
- Any client on this Mac that holds the gateway token can declare an alert. Such
  a client can already send prompts. The text stays visible in the notice.
