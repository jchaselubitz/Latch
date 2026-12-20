//! Optional persisted facts. Never resume or subscribe on this read connection.
use super::*;
use crate::conversation::ConversationItemId;
use std::sync::mpsc::{sync_channel, SyncSender};

pub(super) type Refresh = SyncSender<(String, Option<String>)>;

pub(super) fn start(path: &Path, journal: ActivityJournal) -> Option<Refresh> {
    let path = path.to_owned();
    let (tx, rx) = sync_channel::<(String, Option<String>)>(16);
    thread::Builder::new()
        .name("codex-metadata".into())
        .spawn(move || {
            let mut seen = HashSet::new();
            for (thread, turn) in rx {
                let _ = read(&path, &thread, turn.as_deref(), &journal, &mut seen);
            }
        })
        .ok()?;
    Some(tx)
}

fn read(
    path: &Path,
    thread: &str,
    turn: Option<&str>,
    journal: &ActivityJournal,
    seen: &mut HashSet<String>,
) -> Result<()> {
    let mut socket = connect(path)?;
    let deadline = Instant::now() + Duration::from_secs(5);
    pages(thread, turn, journal, seen, |id, params| {
        send(
            &mut socket,
            json!({"id":id,"method":"thread/metadata/list","params":params}),
        )?;
        while Instant::now() < deadline {
            if let Some(v) = receive(&mut socket)? {
                if v["id"] == id && v.get("method").is_none() {
                    return Ok(v["result"].clone());
                }
            }
        }
        bail!("metadata timeout")
    })
}

fn pages(
    thread: &str,
    turn: Option<&str>,
    journal: &ActivityJournal,
    seen: &mut HashSet<String>,
    mut fetch: impl FnMut(u64, Value) -> Result<Value>,
) -> Result<()> {
    let mut cursors = HashSet::new();
    let mut cursor = None;
    for id in 2..18 {
        let page = fetch(
            id,
            json!({"threadId":thread,"turnId":turn,"limit":32,"cursor":cursor}),
        )?;
        let Some(data) = page["data"].as_array() else {
            break;
        };
        for entry in data.iter().take(32) {
            let Some(t) = entry["turnId"]
                .as_str()
                .filter(|s| !s.is_empty() && s.len() <= 256)
            else {
                continue;
            };
            if turn.is_some_and(|scope| scope != t) {
                continue;
            }
            let r = &entry["record"];
            let Some(kind) = r["type"].as_str() else {
                continue;
            };
            let mut fact = match kind {
                "fileEdits" => {
                    json!({"files":r["files"].as_array().into_iter().flatten().take(16).map(|f|json!({"path":f["path"],"renamedTo":f["renamedTo"],"added":f["added"],"removed":f["removed"]})).collect::<Vec<_>>()})
                }
                "mcpToolCall" | "toolCard" => {
                    json!({"server":r["server"],"tool":r["tool"],"card":r["card"]["type"]})
                }
                "steer" | "steerInlineImage" => json!({"index":r["contentIndex"]}),
                "attachment" => json!({"path":r["path"]}),
                "generatedImage" => json!({"path":r["savedPath"],"status":r["status"]}),
                _ => continue,
            };
            let Some(ordinal) = entry["firstSeenOrdinal"].as_u64() else {
                continue;
            };
            let source = entry["sourceItemId"]
                .as_str()
                .map_or_else(|| format!("ordinal:{ordinal}"), |s| format!("item:{s}"));
            let key = ConversationItemId::derived(
                thread,
                t,
                &json!([source, kind, fact["index"], fact["path"]]).to_string(),
            );
            if let Some(source) = entry["sourceItemId"]
                .as_str()
                .filter(|s| !s.is_empty() && s.len() <= 128)
            {
                fact["sourceKey"] = json!(source_key(source).as_str());
            }
            fact["kind"] = json!(kind);
            fact["key"] = json!(key.as_str());
            fact["threadId"] = json!(thread);
            fact["turnId"] = json!(t);
            let mut bytes = serde_json::to_vec(
                &json!({"method":"latch/codex/metadata","timestamp":crate::time::now_rfc3339_secs(),"params":fact}),
            )?;
            if bytes.len() > 16384 || seen.contains(key.as_str()) {
                continue;
            }
            bytes.push(b'\n');
            write_record(journal, &bytes)?;
            if seen.len() >= 4096 {
                seen.clear()
            }
            seen.insert(key.as_str().to_owned());
        }
        let Some(next) = page["nextCursor"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 8192)
        else {
            break;
        };
        if !cursors.insert(next.to_owned()) {
            break;
        }
        cursor = Some(next.to_owned());
    }
    Ok(())
}

// The lookup is only a locator. The Files handler must still validate a current
// device grant and open beneath its root on every read.
pub(crate) fn source_key(source: &str) -> ConversationItemId {
    ConversationItemId::derived("codex-source", "", source)
}

// Private fixed-size index survives Hub checkpoints and separate gateway processes.
// A collision evicts an older locator. Check the entire id before use.
pub(super) fn slot(dir: &Path, prefix: &str, id: &str) -> Option<PathBuf> {
    let digest = id.strip_prefix("derived-")?;
    if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(dir.join(format!("{prefix}-{}", &digest[..3])))
}

pub(crate) fn register(dir: &Path, id: &str, path: &Path) {
    if !path.is_absolute() || path.as_os_str().len() > 4096 {
        return;
    }
    if let Some(slot) = slot(dir, "codex-preview", id) {
        let _ = write_private(PrivateWrite {
            path: &slot,
            contents: json!([id, path]).to_string().as_bytes(),
            mode: FILE_MODE,
        });
    }
}
pub(crate) fn resolve(home: &LatchHome, reference: &str) -> Option<PathBuf> {
    let (session, id) = reference.split_once(':')?;
    // Files access to the selected root was checked by the caller. A
    // transcript locator also needs the same existing session as the Hub.
    let id_session = SessionId::parse(session).ok()?;
    let paths = home.session(&id_session);
    if !paths.meta().is_file() {
        return None;
    }
    let slot = slot(paths.dir(), "codex-preview", id)?;
    let (stored, path): (String, PathBuf) = serde_json::from_slice(&fs::read(slot).ok()?).ok()?;
    (stored == id).then_some(path)
}

#[test]
fn codex_metadata_pages_keep_scope_and_skip_duplicate_private_payloads() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let journal = Arc::new(Mutex::new(file.reopen().unwrap()));
    let entry = json!({"turnId":"t","sourceItemId":"private-source","firstSeenOrdinal":2,"record":{"type":"steer","contentIndex":1,"input":"secret".repeat(8192),"clientId":"private"}});
    let mut calls = 0;
    let mut seen = HashSet::new();
    for _ in 0..2 {
        pages("thread",Some("t"),&journal,&mut seen,|id,p|{
 calls+=1;
 assert_eq!(p["turnId"],"t");
 if id==2 {assert!(p["cursor"].is_null());return Ok(json!({"data":[],"nextCursor":"more"}))}
 assert_eq!(p["cursor"],"more");
 Ok(json!({"data":[entry,entry,{"turnId":"wrong","record":{"type":"attachment"},"firstSeenOrdinal":4}],"nextCursor":"more"}))
 }).unwrap();
    }
    assert_eq!(calls, 4);
    let saved = fs::read_to_string(file.path()).unwrap();
    assert_eq!(saved.lines().count(), 1);
    assert!(!saved.contains("private") && !saved.contains("secret"));
    assert!(saved.len() < 512);
    println!(
        "metadata fixture {} bytes -> {} journal bytes",
        entry.to_string().len(),
        saved.len()
    );
}
