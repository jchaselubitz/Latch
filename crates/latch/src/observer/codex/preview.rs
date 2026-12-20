//! On-demand reads of saved inline content on an exact-version hosted thread.
use super::*;
use crate::conversation::ConversationItemId;
use base64::{engine::general_purpose::STANDARD, Engine};
use serde::{Deserialize, Serialize};
use std::io::Read;

const MAX_IMAGE_BYTES: usize = 360 * 1024;
const MAX_OUTPUT_BYTES: usize = 4096;
const MAX_IMAGE_PIXELS: u32 = 4 * 1024 * 1024;

pub(super) fn qualified_version(version: &str) -> bool {
    cfg!(target_os = "macos") && version == "codex-cli 0.179.0"
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
enum Part {
    Command,
    Image { index: u32 },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Locator {
    thread: String,
    turn: String,
    item: String,
    part: Part,
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub(crate) enum Preview {
    CommandOutput { text: String, truncated: bool },
    InlinePng { base64: String },
}

fn bound_thread(paths: &SessionPaths) -> Option<String> {
    let v: Value =
        serde_json::from_slice(&fs::read(paths.conversation_source_binding()).ok()?).ok()?;
    (cfg!(target_os = "macos") && v["connector"] == "codex" && v["historicalPreviews"] == true)
        .then(|| {
            v["agentSessionId"]
                .as_str()
                .filter(|s| valid_id(s))
                .map(str::to_owned)
        })
        .flatten()
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 256 && !id.chars().any(char::is_control)
}

/// Called only for a completed root item on its bound hosted journal.
pub(crate) fn register(
    paths: &SessionPaths,
    session: &str,
    params: &Value,
) -> Vec<(ConversationItemId, &'static str, String)> {
    let Some((thread, turn, item)) = (|| {
        let thread = params
            .get("threadId")
            .or_else(|| params.get("thread_id"))?
            .as_str()?;
        let turn = params
            .get("turnId")
            .or_else(|| params.get("turn_id"))?
            .as_str()
            .filter(|s| valid_id(s))?;
        let item = params["item"]["id"].as_str().filter(|s| valid_id(s))?;
        Some((thread, turn, item))
    })() else {
        return vec![];
    };
    let data = &params["item"];
    let parts = match data["type"].as_str() {
        Some("commandExecution" | "CommandExecution")
            if data["status"] == "completed"
                && data
                    .get("exitCode")
                    .or_else(|| data.get("exit_code"))
                    .and_then(Value::as_i64)
                    == Some(0)
                && data
                    .get("aggregatedOutput")
                    .or_else(|| data.get("aggregated_output"))
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.is_empty()) =>
        {
            vec![Part::Command]
        }
        Some("userMessage" | "UserMessage") => data["content"]
            .as_array()
            .into_iter()
            .flatten()
            .take(64)
            .enumerate()
            .filter(|(_, value)| matches!(value["type"].as_str(), Some("image" | "Image")))
            .map(|(index, _)| Part::Image {
                index: index as u32,
            })
            .collect(),
        _ => return vec![],
    };
    if parts.is_empty() || bound_thread(paths).as_deref() != Some(thread) {
        return vec![];
    }
    parts
        .into_iter()
        .filter_map(|part| {
            let locator = Locator {
                thread: thread.to_owned(),
                turn: turn.to_owned(),
                item: item.to_owned(),
                part,
            };
            let key = serde_json::to_string(&locator).ok()?;
            let id = ConversationItemId::derived("codex-history", session, &key);
            let location = metadata::slot(paths.dir(), "codex-history", id.as_str())?;
            let record = serde_json::to_vec(&(id.as_str(), &locator)).ok()?;
            write_private(PrivateWrite {
                path: &location,
                contents: &record,
                mode: FILE_MODE,
            })
            .ok()?;
            let (kind, label) = match locator.part {
                Part::Command => ("historicalCommandOutput", "Saved command output".to_owned()),
                Part::Image { index } => (
                    "historicalInlineImage",
                    format!("Saved inline image · part {}", index + 1),
                ),
            };
            Some((id, kind, label))
        })
        .collect()
}

fn resolve(paths: &SessionPaths, id: &str) -> Option<Locator> {
    if !paths.meta().is_file() {
        return None;
    }
    let file = File::open(metadata::slot(paths.dir(), "codex-history", id)?).ok()?;
    let (stored, locator): (String, Locator) = serde_json::from_reader(file.take(4096)).ok()?;
    (stored == id && bound_thread(paths).as_deref() == Some(locator.thread.as_str()))
        .then_some(locator)
}

pub(crate) fn read(paths: &SessionPaths, id: &str) -> Option<Preview> {
    let locator = resolve(paths, id)?;
    let mut socket = connect(&paths.dir().join("codex.sock")).ok()?;
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut next = 1;
    let value = hydrate(&locator, |method, params| {
        next += 1;
        send(
            &mut socket,
            json!({"id":next,"method":method,"params":params}),
        )
        .ok()?;
        while Instant::now() < deadline {
            if let Some(mut message) = receive(&mut socket).ok()? {
                if message["id"] == next && message.get("method").is_none() {
                    return message.get_mut("result").map(Value::take);
                }
            }
        }
        None
    })?;
    (resolve(paths, id)? == locator).then_some(value)
}

fn hydrate(
    locator: &Locator,
    mut rpc: impl FnMut(&str, Value) -> Option<Value>,
) -> Option<Preview> {
    let mut options = json!({
        "threadId":locator.thread,"turnId":locator.turn,"itemIds":[locator.item],
        "deferImages":true,"deferOutput":{"commandExecution":true,"mcpToolCall":true}
    });
    let deferred = rpc("thread/items/read", options.clone())?;
    let entry = exact_entry(&deferred, locator)?;
    let item = &entry["item"];
    match locator.part {
        Part::Command if entry["outputDeferred"] == true && successful(item) => {
            options["deferOutput"]["commandExecution"] = false.into();
            let hydrated = rpc("thread/items/read", options)?;
            let item = &exact_entry(&hydrated, locator)?["item"];
            if !successful(item) {
                return None;
            }
            let (text, truncated) = redact_output(item["aggregatedOutput"].as_str()?);
            Some(Preview::CommandOutput { text, truncated })
        }
        Part::Image { index } if item["type"] == "userMessage" => {
            let part = item["content"].get(index as usize)?;
            let reference = &part["imageRef"];
            if part["type"] != "image"
                || reference["index"] != index
                || reference["turnId"] != locator.turn
                || reference["itemId"] != locator.item
            {
                return None;
            }
            let data = rpc(
                "thread/images/read",
                json!({
                    "threadId":locator.thread,"turnId":locator.turn,"itemId":locator.item,
                    "index":index,"sourceKey":reference["sourceKey"]
                }),
            )?;
            let encoded = data["url"]
                .as_str()?
                .strip_prefix("data:image/png;base64,")?;
            Some(Preview::InlinePng {
                base64: bounded_png(encoded)?,
            })
        }
        _ => None,
    }
}

fn exact_entry<'a>(response: &'a Value, locator: &Locator) -> Option<&'a Value> {
    let [entry] = response["data"].as_array()?.as_slice() else {
        return None;
    };
    (entry["turnId"] == locator.turn && entry["item"]["id"] == locator.item).then_some(entry)
}

fn successful(item: &Value) -> bool {
    item["type"] == "commandExecution" && item["status"] == "completed" && item["exitCode"] == 0
}

fn redact_output(input: &str) -> (String, bool) {
    let mut end = input.len().min(MAX_OUTPUT_BYTES);
    while !input.is_char_boundary(end) {
        end -= 1;
    }
    let truncated = end < input.len();
    let prefix = &input[..end];
    // Never return the leading fragment of a cut path or credential.
    let prefix = if truncated {
        prefix.rsplit_once('\n').map_or("", |(lines, _)| lines)
    } else {
        prefix
    };
    let text = prefix
        .lines()
        .map(|line| {
            let lowercase = line.to_ascii_lowercase();
            if line.chars().any(|c| c.is_control() && c != '\t')
                || lowercase.contains("authorization")
                || lowercase.contains("password")
                || lowercase.contains("credential")
                || lowercase.contains("secret")
                || lowercase.contains("token")
                || lowercase.contains("api_key")
                || lowercase.contains("api-key")
                || lowercase.contains("apikey")
                || lowercase.contains("private key")
            {
                return "[redacted]".to_owned();
            }
            let line = line
                .split_whitespace()
                .map(|word| {
                    if word.contains(['/', '\\']) || word.contains("%2") || word.contains("%5") {
                        "[redacted]"
                    } else {
                        word
                    }
                })
                .collect::<Vec<_>>()
                .join(" ");
            crate::conversation::codex_request_text(&line, MAX_OUTPUT_BYTES)
        })
        .collect::<Vec<_>>()
        .join("\n");
    let mut cap = text.len().min(MAX_OUTPUT_BYTES);
    while !text.is_char_boundary(cap) {
        cap -= 1;
    }
    (text[..cap].to_owned(), truncated || cap != text.len())
}

fn bounded_png(encoded: &str) -> Option<String> {
    if encoded.len() > MAX_IMAGE_BYTES.div_ceil(3) * 4 {
        return None;
    }
    let bytes = STANDARD.decode(encoded).ok()?;
    let signature = b"\x89PNG\r\n\x1a\n";
    if bytes.len() > MAX_IMAGE_BYTES
        || !bytes.starts_with(signature)
        || bytes.get(8..16)? != b"\x00\x00\x00\x0dIHDR"
    {
        return None;
    }
    let width = u32::from_be_bytes(bytes.get(16..20)?.try_into().ok()?);
    let height = u32::from_be_bytes(bytes.get(20..24)?.try_into().ok()?);
    if width == 0 || height == 0 || width.checked_mul(height)? > MAX_IMAGE_PIXELS {
        return None;
    }
    // Preserve the pixel data and transparency. Discard ancillary metadata
    // such as text chunks and embedded profiles rather than sending it on.
    let mut clean = signature.to_vec();
    let mut rest = bytes.get(8..)?;
    let mut data = false;
    while !rest.is_empty() {
        let len = u32::from_be_bytes(rest.get(..4)?.try_into().ok()?) as usize;
        let kind = rest.get(4..8)?;
        let chunk = rest.get(..len.checked_add(12)?)?;
        rest = rest.get(chunk.len()..)?;
        match kind {
            b"IHDR" if clean.len() == signature.len() => clean.extend_from_slice(chunk),
            b"PLTE" | b"tRNS" => clean.extend_from_slice(chunk),
            b"IDAT" => {
                data = true;
                clean.extend_from_slice(chunk);
            }
            b"IEND" if len == 0 && data && rest.is_empty() => {
                clean.extend_from_slice(chunk);
                return Some(STANDARD.encode(clean));
            }
            _ if kind[0].is_ascii_lowercase() => {}
            _ => return None,
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn locator(part: Part) -> Locator {
        Locator {
            thread: "thread".into(),
            turn: "turn".into(),
            item: "source".into(),
            part,
        }
    }

    #[test]
    fn historical_preview_gate_is_exact() {
        assert_eq!(
            qualified_version("codex-cli 0.179.0"),
            cfg!(target_os = "macos")
        );
        assert!(!qualified_version("codex-cli 0.178.0"));
        assert!(!qualified_version("codex-cli 0.179.1"));
    }

    fn command(output: &str, deferred: bool) -> Value {
        json!({"data":[{"turnId":"turn","outputDeferred":deferred,"item":{
            "id":"source","type":"commandExecution","status":"completed","exitCode":0,
            "aggregatedOutput":output
        }}]})
    }

    #[test]
    fn command_hydrates_exactly_one_completed_item_and_bounds_disclosed_text() {
        let saved = format!(
            "Ready\nAuthorization: Bearer synthetic\n/private/sandbox/stuff\n{}",
            "A safe output line\n".repeat(300)
        );
        let mut calls = 0;
        let found = hydrate(&locator(Part::Command), |method, params| {
            assert_eq!(method, "thread/items/read");
            assert_eq!(params["itemIds"], json!(["source"]));
            calls += 1;
            if calls == 1 {
                assert_eq!(params["deferOutput"]["commandExecution"], true);
                Some(command("", true))
            } else {
                assert_eq!(params["deferOutput"]["commandExecution"], false);
                Some(command(&saved, false))
            }
        });
        let Some(Preview::CommandOutput { text, truncated }) = found else {
            panic!("missing output")
        };
        assert_eq!(calls, 2);
        assert!(truncated && text.len() <= MAX_OUTPUT_BYTES);
        assert!(text.starts_with("Ready\n[redacted]\n[redacted]\n"));
        assert!(!text.contains("synthetic") && !text.contains("sandbox"));

        for response in [
            json!({"data":[]}),
            json!({"data":[{"turnId":"changed","item":{"id":"source"}}]}),
            json!({"data":[{"turnId":"turn","item":{"id":"other"}}]}),
        ] {
            let mut calls = 0;
            assert!(hydrate(&locator(Part::Command), |_, _| {
                calls += 1;
                Some(response.clone())
            })
            .is_none());
            assert_eq!(calls, 1);
        }
    }

    #[test]
    fn image_requires_exact_saved_index_and_rejects_non_inline_urls() {
        let image = locator(Part::Image { index: 1 });
        let source = json!({"data":[{"turnId":"turn","item":{
            "id":"source","type":"userMessage","content":[{"type":"text"},{"type":"image",
            "imageRef":{"index":1,"itemId":"source","turnId":"turn","sourceKey":"private"}}]
        }}]});
        let mut calls = 0;
        assert!(hydrate(&image, |method, params| {
            calls += 1;
            if method == "thread/items/read" {
                assert_eq!(params["deferImages"], true);
                Some(source.clone())
            } else {
                assert_eq!(method, "thread/images/read");
                assert_eq!(params["index"], 1);
                assert_eq!(params["sourceKey"], "private");
                Some(json!({"url":"file:///private/sandbox/source.png"}))
            }
        })
        .is_none());
        assert_eq!(calls, 2);
        assert!(hydrate(&locator(Part::Image { index: 0 }), |method, _| {
            assert_eq!(method, "thread/items/read");
            Some(source.clone())
        })
        .is_none());
    }

    #[test]
    fn png_preview_drops_metadata_and_rejects_excessive_dimensions() {
        let encoded = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVQIHWP4z8DwHwAFgAI/ScLttAAAAABJRU5ErkJggg==";
        let mut bytes = STANDARD.decode(encoded).unwrap();
        let end = bytes.len() - 12;
        bytes.splice(
            end..end,
            b"\x00\x00\x00\x04tEXtpath\x00\x00\x00\x00".iter().copied(),
        );
        assert_eq!(
            bounded_png(&STANDARD.encode(&bytes)).as_deref(),
            Some(encoded)
        );
        bytes[16..20].copy_from_slice(&u32::MAX.to_be_bytes());
        assert!(bounded_png(&STANDARD.encode(bytes)).is_none());
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn references_deduplicate_and_expire_with_the_binding() {
        let temp = tempfile::tempdir().unwrap();
        let paths = SessionPaths::new(temp.path());
        fs::write(paths.meta(), b"{}").unwrap();
        let binding = |thread| {
            fs::write(
                paths.conversation_source_binding(),
                json!({
                    "connector":"codex","agentSessionId":thread,"historicalPreviews":true
                })
                .to_string(),
            )
            .unwrap();
        };
        binding("thread");
        let p = json!({"threadId":"thread","turnId":"turn","item":{
            "id":"source","type":"userMessage","content":[{"type":"image"},{"type":"image"}]
        }});
        let first = register(&paths, "session", &p);
        assert_eq!(first, register(&paths, "session", &p));
        assert_eq!(first.len(), 2);
        assert_ne!(first[0].0, first[1].0);
        let id = first[0].0.as_str();
        assert!(resolve(&paths, id).is_some());
        let live = json!({"threadId":"thread","turnId":"turn","item":{
            "id":"command","type":"commandExecution","status":"completed","exitCode":0,"aggregatedOutput":"ok"
        }});
        let persisted = json!({"thread_id":"thread","turn_id":"turn","item":{
            "id":"command","type":"CommandExecution","status":"completed","exit_code":0,"aggregated_output":"ok"
        }});
        let from_live = register(&paths, "session", &live);
        assert_eq!(from_live.len(), 1);
        assert_eq!(from_live, register(&paths, "session", &persisted));
        binding("other");
        assert!(resolve(&paths, id).is_none());
        assert!(register(&paths, "session", &p).is_empty());
        binding("thread");
        fs::remove_file(paths.meta()).unwrap();
        assert!(resolve(&paths, id).is_none());
    }
}
