//! Request lifetimes are scoped to one app-server connection. The private
//! answer endpoint can only reach the current connection's exact request.
use std::collections::HashMap;
use std::io::Write;
use std::os::unix::net::{UnixListener, UnixStream};

use anyhow::Result;
use serde_json::{json, Value};

use super::requests::Request;
use super::{answers, send, Relay, Socket};

const MAX_PENDING: usize = 12;
const MAX_PATCH_BYTES: usize = 24 * 1024;

struct Pending {
    request: Request,
    submitted: Option<(Option<String>, UnixStream)>,
}

pub(super) struct LiveRequests {
    nonce: String,
    next_request: u64,
    pending: HashMap<Value, Pending>,
    patches: HashMap<(String, String), Value>,
}

impl LiveRequests {
    pub fn new() -> Result<Self> {
        Ok(Self {
            nonce: crate::util::random_hex(16)?,
            next_request: 0,
            pending: HashMap::new(),
            patches: HashMap::new(),
        })
    }

    pub fn open(&mut self, relay: &mut Relay, event: &Value, answerable: bool) -> Result<()> {
        if self.pending.len() >= MAX_PENDING || self.pending.contains_key(&event["id"]) {
            return Ok(());
        }
        let id = format!("codex:{}:{}", self.nonce, self.next_request);
        let Some(mut request) = Request::new(event, id) else {
            return Ok(());
        };
        if let Some(item) = &request.item {
            if let Some(changes) = self.patches.get(&(request.thread.clone(), item.clone())) {
                request.changes(changes);
            }
        }
        if !answerable && request.view.metadata.answerable == Some(true) {
            request.view.metadata.answerable = Some(false);
            request.view.metadata.reason = Some("Answer this request at the Mac.".into());
        }
        self.next_request += 1;
        project(relay, &request)?;
        self.pending.insert(
            request.rpc_id.clone(),
            Pending {
                request,
                submitted: None,
            },
        );
        Ok(())
    }

    pub fn activity(&mut self, relay: &mut Relay, event: &Value) -> Result<()> {
        let p = &event["params"];
        let Some(thread) = p["threadId"].as_str() else {
            return Ok(());
        };
        let (item, changes) = match event["method"].as_str() {
            Some("item/started") if p["item"]["type"] == "fileChange" => {
                (&p["item"]["id"], &p["item"]["changes"])
            }
            Some("item/fileChange/patchUpdated") => (&p["itemId"], &p["changes"]),
            Some("item/completed") if p["item"]["type"] == "fileChange" => {
                if let Some(item) = p["item"]["id"].as_str() {
                    self.patches.remove(&(thread.to_owned(), item.to_owned()));
                }
                return Ok(());
            }
            _ => return Ok(()),
        };
        let Some(item) = item.as_str() else {
            return Ok(());
        };
        if !changes.is_array() {
            return Ok(());
        }
        if self.patches.len() < MAX_PENDING && changes.to_string().len() <= MAX_PATCH_BYTES {
            self.patches
                .insert((thread.into(), item.into()), changes.clone());
        }
        for pending in self.pending.values_mut().filter(|pending| {
            pending.request.thread == thread
                && pending.request.item.as_deref() == Some(item)
                && pending.request.view.metadata.request_kind.as_deref() == Some("file_change")
        }) {
            pending.request.changes(changes);
            project(relay, &pending.request)?;
        }
        Ok(())
    }

    pub fn resolved(&mut self, relay: &mut Relay, data: &Value) -> Result<()> {
        let id = &data["requestId"];
        if self
            .pending
            .get(id)
            .is_none_or(|pending| data["threadId"] != pending.request.thread)
        {
            return Ok(());
        }
        let Some(pending) = self.pending.remove(id) else {
            return Ok(());
        };
        let (source, decision, stream) = match pending.submitted {
            Some((decision, stream)) => ("phone", decision, Some(stream)),
            None => ("terminal", None, None),
        };
        close(relay, &pending.request.view.id, source, decision)?;
        if let Some(mut stream) = stream {
            let _ = stream.write_all(b"Y");
        }
        Ok(())
    }

    pub fn disconnected(self, relay: &mut Relay) -> Result<()> {
        for pending in self.pending.into_values() {
            close(relay, &pending.request.view.id, "timeout", None)?;
        }
        Ok(())
    }

    pub fn accept(&mut self, listener: Option<&UnixListener>, codex: &mut Socket) -> Result<()> {
        let Some(listener) = listener else {
            return Ok(());
        };
        let Ok((mut stream, _)) = listener.accept() else {
            return Ok(());
        };
        let Ok(input) = answers::read_selection(&mut stream) else {
            return Ok(());
        };
        self.reply(input, stream, codex)
    }

    fn reply(&mut self, input: Value, mut stream: UnixStream, codex: &mut Socket) -> Result<()> {
        stream.set_write_timeout(Some(super::IO_TIMEOUT))?;
        let Some((pending, decision, result)) = self.pending.values_mut().find_map(|pending| {
            if pending.submitted.is_some() {
                return None;
            }
            let (decision, result) = pending.request.answer(&input)?;
            Some((pending, decision, result))
        }) else {
            let _ = stream.write_all(b"N");
            return Ok(());
        };
        send(codex, json!({"id":pending.request.rpc_id,"result":result}))?;
        pending.submitted = Some((decision, stream));
        Ok(())
    }
}

fn project(relay: &mut Relay, request: &Request) -> Result<()> {
    relay.append(json!({"method":"latch/codex/request/open","params":request.view}))
}

fn close(relay: &mut Relay, id: &str, source: &str, decision: Option<String>) -> Result<()> {
    relay.append(json!({"method":"latch/codex/request/closed","params":{"id":id,"source":source,"decision":decision}}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::io::Read;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use tungstenite::protocol::Role;

    use crate::conversation::{
        Connector, ConnectorMutation, ConversationItemKind, JsonlConnector, PollBudget,
        RequestStatus, ResolutionSource,
    };
    use crate::session::paths::{LatchHome, SessionId};

    fn fixture() -> Vec<Value> {
        include_str!("../../../../../fixtures/conversation/codex/app-server/requests.jsonl")
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn relay(dir: &std::path::Path) -> Relay {
        let journal_path = dir.join("journal.jsonl");
        Relay {
            home: LatchHome::new(dir),
            session: SessionId::parse("ses_fixture").unwrap(),
            binding: dir.join("binding.json"),
            journal: Arc::new(Mutex::new(File::create(&journal_path).unwrap())),
            journal_path,
            root: Some("root".into()),
            children: HashMap::new(),
            child_offsets: HashMap::new(),
            rollout: None,
            rollout_offset: 0,
            rollout_prefix_done: true,
            historical_previews: false,
            replay: true,
            completed: Default::default(),
        }
    }

    #[test]
    fn multi_agent_activity_discovers_child_for_live_and_rollout_recovery() {
        for live in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let mut observer = relay(dir.path());
            if live {
                let subscribed = ["root".to_owned()].into_iter().collect();
                observer.notification(
                    json!({"method":"item/completed","params":{"threadId":"root","turnId":"parent-turn",
                        "item":{"id":"spawn","type":"subAgentActivity","kind":"started","agentThreadId":"child"}}}),
                    &subscribed,
                ).unwrap();
            } else {
                let parent = dir.path().join("parent.jsonl");
                std::fs::write(&parent, concat!(
                    r#"{"type":"event_msg","payload":{"type":"item_completed","thread_id":"root","turn_id":"parent-turn","item":{"id":"spawn","type":"SubAgentActivity","kind":"started","agent_thread_id":"child"}}}"#,
                    "\n",
                    r#"{"type":"event_msg","payload":{"type":"item_completed","thread_id":"root","turn_id":"parent-turn","item":{"id":"done","type":"SubAgentActivity","kind":"completed","agent_thread_id":"child"}}}"#,
                    "\n",
                )).unwrap();
                observer.rollout = Some(parent);
                observer.catch_up_rollout().unwrap();
            }
            assert_eq!(observer.children["child"].parent, "root");
            let child = dir.path().join("child.jsonl");
            std::fs::write(&child, concat!(
                r#"{"type":"event_msg","payload":{"type":"item_completed","thread_id":"child","turn_id":"child-turn","item":{"type":"CommandExecution","id":"child-command"}}}"#,
                "\n",
            )).unwrap();
            let metadata = json!({"path":child,"parentThreadId":"root"});
            observer.bootstrap_child(&metadata, "child").unwrap();
            observer.bootstrap_child(&metadata, "child").unwrap();
            let journal = std::fs::read_to_string(observer.journal_path).unwrap();
            assert_eq!(journal.matches("child-command").count(), 1);
            assert!(journal.contains(r#""latchParentSubagentId":"child""#));
            assert!(!journal.contains("thread/started"));
        }
    }

    #[test]
    fn oversized_codex_rows_survive_relay_history_and_live_admission() {
        use super::super::{transcript::MAX_CODEX_ROW_BYTES, EarlyItems};
        use crate::conversation::{MessageRole, ToolStatus};
        use std::collections::HashSet;

        for live in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let mut observer = relay(dir.path());
            let row = |item: Value| {
                if live {
                    json!({"method":"item/completed","params":{"threadId":"root","turnId":"t","item":item}})
                } else {
                    json!({"type":"event_msg","payload":{"type":"item_completed","thread_id":"root",
                        "turn_id":"t","item":item}})
                }
            };
            let prompt = row(json!({"type":if live {"userMessage"} else {"UserMessage"},
                "id":"prompt","content":[{"type":"image","url":"PRIVATE_IMAGE".repeat(220_000)},
                {"type":"text","text":"describe"}]}));
            let output = format!(
                "TOKEN=discard-secret beginning {}{}",
                "ok ".repeat(512),
                "RAW_OUTPUT\n".repeat(250_000),
            );
            let mut item = json!({"type":if live {"commandExecution"} else {"CommandExecution"},
                "id":"command","command":"echo hello","exitCode":0});
            item[if live {
                "aggregatedOutput"
            } else {
                "aggregated_output"
            }] = json!(output);
            let command = row(item);
            let next = row(json!({"type":"agentMessage","id":"next","text":"following"}));
            let input_bytes = [&prompt, &command, &next]
                .iter()
                .map(|row| row.to_string().len() + 1)
                .sum::<usize>();

            if live {
                let mut early = EarlyItems::default();
                early.push(prompt).unwrap();
                early.push(command).unwrap();
                assert!(early.bytes < 8 * 1024);
                let subscribed = HashSet::from(["root".to_owned()]);
                early.flush(&mut observer, "root", &subscribed).unwrap();
                observer.notification(next, &subscribed).unwrap();
            } else {
                let path = dir.path().join("rollout.jsonl");
                let mut file = File::create(&path).unwrap();
                let prompt = prompt.to_string();
                let split = prompt.len() - 7;
                file.write_all(&prompt.as_bytes()[..split]).unwrap();
                let mut offset = 0;
                observer.read_rollout(&path, &mut offset, None).unwrap();
                assert_eq!(offset, 0);
                assert_eq!(observer.journal_path.metadata().unwrap().len(), 0);
                writeln!(file, "{}", &prompt[split..]).unwrap();
                writeln!(file, "{command}").unwrap();
                let chunk = [b'X'; 8192];
                for _ in 0..MAX_CODEX_ROW_BYTES / chunk.len() {
                    file.write_all(&chunk).unwrap();
                }
                writeln!(file, "{prompt}\n{prompt}malformed\n{next}").unwrap();
                observer.read_rollout(&path, &mut offset, None).unwrap();
                assert_eq!(offset, file.metadata().unwrap().len());
                observer.read_rollout(&path, &mut offset, None).unwrap();
            }

            let journal = std::fs::read_to_string(&observer.journal_path).unwrap();
            assert_eq!(journal.lines().count(), 3);
            assert!(journal.len() < 8 * 1024);
            assert!(!journal.contains("PRIVATE_IMAGE"));
            assert!(!journal.contains("RAW_OUTPUT"));
            if live {
                assert!(journal.contains("beginning"));
            } else {
                assert!(!journal.contains("discard-secret"));
            }
            eprintln!(
                "live={live}: {input_bytes} supported input bytes to {} journal bytes",
                journal.len()
            );
            let mut connector = JsonlConnector::fixture("codex", observer.journal_path);
            let batch = connector
                .poll(PollBudget {
                    max_records: 10,
                    max_bytes: crate::conversation::MAX_CONVERSATION_BATCH_BYTES,
                    deadline: Duration::from_secs(1),
                })
                .unwrap();
            let items = batch
                .mutations
                .iter()
                .filter_map(|change| match change {
                    ConnectorMutation::Upsert(item) => Some(item),
                    _ => None,
                })
                .collect::<Vec<_>>();
            assert_eq!(
                items
                    .iter()
                    .map(|item| item.id.as_str())
                    .collect::<Vec<_>>(),
                ["prompt", "command", "next"]
            );
            assert!(
                matches!(&items[0].kind, ConversationItemKind::Message {role: MessageRole::User, text, ..}
                if text == "describe\n\nAttached file: image")
            );
            assert!(
                matches!(&items[1].kind, ConversationItemKind::Tool {status: ToolStatus::Succeeded, summary, ..}
                if !summary.contains("discard-secret") && summary.contains("echo hello"))
            );
        }
    }

    #[test]
    #[ignore = "set LATCH_ROLLOUT to a private local JSONL file"]
    fn measure_rollout_suffix() {
        use std::io::{BufRead, BufReader};
        let path = std::path::PathBuf::from(std::env::var_os("LATCH_ROLLOUT").unwrap());
        let mut offsets = Vec::new();
        let mut end = 0;
        for line in BufReader::new(File::open(&path).unwrap()).split(b'\n') {
            let line = line.unwrap();
            if let Ok(record) = serde_json::from_slice::<Value>(&line) {
                if record["payload"]["type"] == "task_started" {
                    offsets.push(end);
                }
            }
            end += line.len() as u64 + 1;
        }
        assert!(!offsets.is_empty(), "recording has no task_started events");
        let mut windows = vec![1, 10.min(offsets.len()), offsets.len()];
        windows.dedup();
        for turns in windows {
            let dir = tempfile::tempdir().unwrap();
            let mut observer = relay(dir.path());
            let mut offset = offsets[offsets.len() - turns];
            let start = offset;
            let now = std::time::Instant::now();
            observer.read_rollout(&path, &mut offset, None).unwrap();
            eprintln!(
                "{turns} turns: {} input bytes, {} journal bytes, {:?}",
                offset - start,
                observer.journal_path.metadata().unwrap().len(),
                now.elapsed()
            );
        }
    }

    #[test]
    fn resume_merges_disk_and_racing_items_without_owning_approvals() {
        use super::super::EarlyItems;
        for warm in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let mut observer = relay(dir.path());
            observer.rollout_prefix_done = warm;
            let path = dir.path().join("rollout");
            let disk = json!({"type":"event_msg","payload":{"type":"item_completed",
                "thread_id":"root","turn_id":"turn","item":{"type":"CommandExecution","id":"done"}}});
            let prefix = format!(
                "{}\n",
                json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"turn"}})
            );
            std::fs::write(&path, format!("{prefix}{disk}\n")).unwrap();
            let mut previous = None;
            if warm {
                observer.rollout_offset = prefix.len() as u64;
                let mut old = LiveRequests::new().unwrap();
                old.open(&mut observer, &fixture()[0], true).unwrap();
                previous = Some(old.pending.values().next().unwrap().request.view.id.clone());
                old.disconnected(&mut observer).unwrap();
            }
            observer.rollout = Some(path);
            let mut requests = LiveRequests::new().unwrap();
            requests.open(&mut observer, &fixture()[0], true).unwrap();
            let owner = requests
                .pending
                .values()
                .next()
                .unwrap()
                .request
                .view
                .id
                .clone();
            assert_ne!(previous.as_ref(), Some(&owner));
            let mut early = EarlyItems::default();
            let start = |thread: &str, id: &str, command: &str| {
                json!({"method":"item/started",
                "params":{"threadId":thread,"turnId":"turn","item":{"id":id,"type":"commandExecution","command":command}}})
            };
            early.push(start("root", "done", "stale")).unwrap();
            early.push(start("root", "active", "first")).unwrap();
            early.push(start("root", "active", "updated")).unwrap();
            early.push(start("child", "done", "child")).unwrap();
            observer.catch_up_rollout().unwrap();
            observer.rollout_prefix_done = true;
            observer.remember_child("root", "child", false);
            let subscribed = ["root".to_owned(), "child".to_owned()]
                .into_iter()
                .collect();
            for thread in ["root", "child"] {
                early.flush(&mut observer, thread, &subscribed).unwrap();
            }
            for id in ["active", "missing-start"] {
                let mut event = start("root", id, "final");
                event["method"] = json!("item/completed");
                observer.notification(event, &subscribed).unwrap();
                observer
                    .notification(start("root", id, "stale"), &subscribed)
                    .unwrap();
            }
            let records = std::fs::read_to_string(&observer.journal_path).unwrap();
            let commands: Vec<String> = records
                .lines()
                .map(|line| serde_json::from_str::<Value>(line).unwrap())
                .filter_map(|v| v["params"]["item"]["command"].as_str().map(str::to_owned))
                .collect();
            assert_eq!(commands, ["updated", "child", "final", "final"]);
            assert!(records.contains("item_completed"));
            assert_eq!(records.contains("task_started"), !warm);
            assert_eq!(requests.pending.len(), 1);
            assert_eq!(
                requests.pending.values().next().unwrap().request.view.id,
                owner
            );
        }
    }

    fn answer(request: &Request, option: &str) -> Option<Value> {
        request
            .answer(&json!({"requestId":request.view.id, "optionId":option}))
            .map(|(_, reply)| reply)
    }

    #[test]
    fn fixture_requests_translate_to_phone_cards_and_exact_server_replies() {
        let cases = fixture();
        let expectations = [
            ("command", true),
            ("file_change", true),
            ("network", true),
            ("permissions", true),
            ("question", true),
            ("question", false),
            ("elicitation_form", true),
            ("elicitation_url", true),
            ("mcp_tool", true),
            ("browser", true),
            ("app_access", true),
            ("elicitation_form", false),
            ("mcp_tool", false),
            ("command", true),
            ("file_change", true),
        ];
        let dir = tempfile::tempdir().unwrap();
        let mut relay = relay(dir.path());
        for (index, (event, (kind, answerable))) in cases.iter().zip(expectations).enumerate() {
            let request = Request::new(event, format!("req-{index}")).unwrap();
            assert_eq!(request.view.metadata.request_kind.as_deref(), Some(kind));
            assert_eq!(request.view.metadata.answerable, Some(answerable));
            let mut requests = LiveRequests::new().unwrap();
            requests.open(&mut relay, event, true).unwrap();
            requests
                .resolved(
                    &mut relay,
                    &json!({"threadId":"root","requestId":event["id"]}),
                )
                .unwrap();
            match index {
                0 => {
                    assert!(answer(&request, "deny").is_none());
                    assert!(answer(&request, "allow_session").is_none());
                    assert_eq!(
                        answer(&request, "allow_always").unwrap()["decision"]
                            ["acceptWithExecpolicyAmendment"]["execpolicy_amendment"],
                        json!(["touch", "report.txt"])
                    );
                }
                1 => assert_eq!(request.view.metadata.details["grantRoot"], "/work"),
                2 => {
                    assert_eq!(request.view.metadata.details["host"], "example.test");
                    assert_eq!(
                        answer(&request, "deny_always").unwrap()["decision"]
                            ["applyNetworkPolicyAmendment"]["network_policy_amendment"]["action"],
                        "deny"
                    );
                }
                3 => {
                    assert_eq!(answer(&request, "allow_once").unwrap()["scope"], "turn");
                    assert_eq!(
                        answer(&request, "allow_session").unwrap()["permissions"],
                        event["params"]["permissions"]
                    );
                    assert_eq!(answer(&request, "deny").unwrap()["permissions"], json!({}));
                }
                4 => {
                    let input = json!({"requestId":request.view.id,"answers":{"Which language?":"English"}});
                    assert_eq!(
                        request.answer(&input).unwrap().1,
                        json!({"answers":{"language":{"answers":["English"]}}})
                    );
                }
                5 => assert!(request.view.questions.is_empty()),
                6 => {
                    assert!(request.answer(&json!({"requestId":request.view.id,"optionId":"submit_form","form":{"count":0}})).is_none());
                    assert_eq!(request.answer(&json!({"requestId":request.view.id,"optionId":"submit_form","form":{"count":2}})).unwrap().1, json!({"action":"accept","content":{"count":2}}));
                }
                7 => assert_eq!(answer(&request, "open_url").unwrap()["action"], "accept"),
                8 => assert_eq!(request.view.metadata.details["connectorName"], "Notes"),
                9 => assert_eq!(
                    request.view.metadata.details["origin"],
                    "https://example.test"
                ),
                10 => {
                    assert_eq!(request.view.metadata.details["appName"], "TextEdit");
                    assert!(answer(&request, "allow_once").is_none());
                    assert_eq!(
                        answer(&request, "allow_session").unwrap()["_meta"]["persist"],
                        "session"
                    );
                }
                13 => assert_eq!(
                    answer(&request, "allow_session").unwrap()["decision"],
                    "approved_for_session"
                ),
                14 => assert_eq!(
                    request.view.metadata.details["changes"][0]["diff"],
                    "-old\n+new"
                ),
                _ => {}
            }
        }
        let journal = std::fs::read_to_string(&relay.journal_path).unwrap();
        assert!(!journal.contains("fixture-challenge-private"));
        assert!(!journal.contains("Secret fixture prompt"));
        assert!(!journal.contains("do not project"));

        let mut connector = JsonlConnector::fixture("codex", relay.journal_path);
        let poll = connector
            .poll(PollBudget {
                max_records: 100,
                max_bytes: 256 * 1024,
                deadline: Duration::from_secs(1),
            })
            .unwrap();
        let mut pending = Vec::new();
        let mut closed = 0;
        for item in poll.mutations {
            let ConnectorMutation::Upsert(item) = item else {
                continue;
            };
            match item.kind {
                ConversationItemKind::Request {
                    status: RequestStatus::Pending,
                    metadata,
                    ..
                } => {
                    pending.push((metadata.request_kind.unwrap(), metadata.answerable.unwrap()));
                }
                ConversationItemKind::Request {
                    status: RequestStatus::Resolved,
                    metadata,
                    ..
                } => {
                    assert_eq!(metadata.resolved_by, Some(ResolutionSource::Terminal));
                    closed += 1;
                }
                _ => {}
            }
        }
        assert_eq!(
            pending,
            expectations.map(|(kind, answerable)| (kind.to_owned(), answerable))
        );
        assert_eq!(closed, expectations.len());
    }

    #[test]
    fn stale_answer_cannot_reach_a_new_callback_and_the_phone_waits_for_resolution() {
        let dir = tempfile::tempdir().unwrap();
        let mut relay = relay(dir.path());
        let mut requests = LiveRequests::new().unwrap();
        let mut first = fixture().remove(0);
        requests.open(&mut relay, &first, true).unwrap();
        let old = requests.pending[&json!(1)].request.view.id.clone();
        requests
            .resolved(&mut relay, &json!({"threadId":"root","requestId":1}))
            .unwrap();

        // Simulate a different request even if the app-server reused an RPC id.
        first["params"]["approvalId"] = json!("outside-sandbox-retry");
        first["params"]["reason"] = json!("Retry outside the sandbox");
        first["params"]["availableDecisions"] = json!(["accept", "cancel"]);
        requests.open(&mut relay, &first, true).unwrap();
        let retry = &requests.pending[&json!(1)].request;
        assert!(answer(retry, "allow_always").is_none());
        assert!(answer(retry, "allow_conversation").is_none());
        let next = retry.view.id.clone();

        let (client, server) = UnixStream::pair().unwrap();
        server
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        let mut socket = Socket::from_raw_socket(client, Role::Client, None);
        let mut server = Socket::from_raw_socket(server, Role::Server, None);
        let (tx, mut rx) = UnixStream::pair().unwrap();
        requests
            .reply(
                json!({"requestId":old,"optionId":"allow_once"}),
                tx,
                &mut socket,
            )
            .unwrap();
        let mut signal = [0u8; 1];
        rx.read_exact(&mut signal).unwrap();
        assert_eq!(signal, [b'N']);

        let (tx, mut rx) = UnixStream::pair().unwrap();
        requests
            .reply(
                json!({"requestId":next,"optionId":"allow_once"}),
                tx,
                &mut socket,
            )
            .unwrap();
        let reply: Value = serde_json::from_str(server.read().unwrap().to_text().unwrap()).unwrap();
        assert_eq!(reply, json!({"id":1,"result":{"decision":"accept"}}));
        requests
            .resolved(
                &mut relay,
                &json!({"threadId":"another-thread","requestId":1}),
            )
            .unwrap();
        assert!(requests.pending.contains_key(&json!(1)));
        requests
            .resolved(&mut relay, &json!({"threadId":"root","requestId":1}))
            .unwrap();
        rx.read_exact(&mut signal).unwrap();
        assert_eq!(signal, [b'Y']);

        requests.open(&mut relay, &first, true).unwrap();
        requests.disconnected(&mut relay).unwrap();
        let journal = std::fs::read_to_string(&relay.journal_path).unwrap();
        let sources: Vec<_> = journal
            .lines()
            .filter_map(|line| {
                let event: Value = serde_json::from_str(line).unwrap();
                event["params"]["source"].as_str().map(str::to_owned)
            })
            .collect();
        assert_eq!(sources, ["terminal", "phone", "timeout"]);
    }
}
