//! Compact known bulky fields before allocating a JSON value for an oversized
//! Codex transcript row. The original source still owns the line boundary.
use std::fmt;

use serde::de::{Error, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::{value::RawValue, Value};

pub(crate) const MAX_RECORD_BYTES: usize = 1024 * 1024;
pub(crate) const MAX_CODEX_ROW_BYTES: usize = 16 * MAX_RECORD_BYTES;

const OUTPUT_OMITTED: &str = r#""[Output omitted]""#;
const IMAGE_BLOCK: &str = r#"{"type":"image"}"#;

pub(crate) fn is_user_message(kind: &str) -> bool {
    matches!(kind, "userMessage" | "UserMessage")
}

pub(crate) fn is_image(kind: &str) -> bool {
    matches!(
        kind,
        "image" | "Image" | "localImage" | "local_image" | "LocalImage"
    )
}

/// Small records keep their usual parser. Oversized records are eligible only
/// if known bulky fields can be reduced enough to fit the normal limit.
pub(crate) fn parse_row(line: &[u8]) -> Option<Value> {
    if line.len() <= MAX_RECORD_BYTES {
        return serde_json::from_slice(line).ok();
    }
    let text = std::str::from_utf8(line).ok()?;
    let compact = compact_row(text)?;
    serde_json::from_slice(&compact).ok()
}

#[derive(Deserialize)]
struct Envelope<'a> {
    #[serde(rename = "type")]
    kind: Option<&'a str>,
    method: Option<&'a str>,
    #[serde(borrow)]
    payload: Option<ItemEnvelope<'a>>,
    #[serde(borrow)]
    params: Option<ItemEnvelope<'a>>,
}

#[derive(Deserialize)]
struct ItemEnvelope<'a> {
    #[serde(rename = "type")]
    kind: Option<&'a str>,
    #[serde(borrow)]
    item: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct Item<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
    #[serde(borrow)]
    content: Option<&'a RawValue>,
    #[serde(borrow)]
    aggregated_output: Option<&'a RawValue>,
    #[serde(borrow, rename = "aggregatedOutput")]
    live_output: Option<&'a RawValue>,
    #[serde(borrow)]
    stdout: Option<&'a RawValue>,
    #[serde(borrow)]
    stderr: Option<&'a RawValue>,
    #[serde(borrow)]
    result: Option<&'a RawValue>,
    #[serde(borrow)]
    arguments: Option<&'a RawValue>,
    #[serde(borrow)]
    raw_content: Option<&'a RawValue>,
    #[serde(borrow)]
    output: Option<&'a RawValue>,
    #[serde(borrow)]
    content_items: Option<&'a RawValue>,
    #[serde(borrow, rename = "contentItems")]
    live_content_items: Option<&'a RawValue>,
}

struct ImageBlocks<'a>(Vec<&'a RawValue>);

impl<'de> Deserialize<'de> for ImageBlocks<'de> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Images;
        impl<'de> Visitor<'de> for Images {
            type Value = ImageBlocks<'de>;

            fn expecting(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
                out.write_str("a bounded array of Codex input blocks")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                #[derive(Deserialize)]
                struct Block<'a> {
                    #[serde(rename = "type")]
                    kind: &'a str,
                }
                let mut images = Vec::new();
                let mut blocks = 0;
                while let Some(raw) = seq.next_element::<&RawValue>()? {
                    blocks += 1;
                    if blocks > 4096 {
                        return Err(A::Error::custom("too many Codex input blocks"));
                    }
                    let block: Block = serde_json::from_str(raw.get()).map_err(A::Error::custom)?;
                    if is_image(block.kind) {
                        images.push(raw);
                    }
                }
                Ok(ImageBlocks(images))
            }
        }
        deserializer.deserialize_seq(Images)
    }
}

/// Borrow the JSON ranges and validate their syntax without decoding the
/// discarded strings or subtrees. Copy at most one normal record.
fn compact_row(line: &str) -> Option<Vec<u8>> {
    if line.len() > MAX_CODEX_ROW_BYTES {
        return None;
    }
    let record: Envelope = serde_json::from_str(line).ok()?;
    let item = match (record.method, record.kind) {
        (Some("item/started" | "item/completed"), _) => record.params?.item?,
        (None, Some("event_msg")) => {
            record
                .payload
                .filter(|payload| payload.kind == Some("item_completed"))?
                .item?
        }
        _ => return None,
    };
    let item: Item = serde_json::from_str(item.get()).ok()?;
    let mut edits: Vec<(&RawValue, &str)> = Vec::new();
    if is_user_message(item.kind) {
        let images: ImageBlocks = serde_json::from_str(item.content?.get()).ok()?;
        edits.extend(images.0.into_iter().map(|block| (block, IMAGE_BLOCK)));
    } else {
        let (fields, replacement): (&[Option<&RawValue>], _) = match item.kind {
            "commandExecution" | "CommandExecution" => (
                &[
                    item.aggregated_output,
                    item.live_output,
                    item.stdout,
                    item.stderr,
                ],
                OUTPUT_OMITTED,
            ),
            "mcpToolCall" | "McpToolCall" | "dynamicToolCall" | "DynamicToolCall" => (
                &[
                    item.result,
                    item.arguments,
                    item.output,
                    item.content_items,
                    item.live_content_items,
                ],
                "null",
            ),
            "reasoning" | "Reasoning" => (&[item.raw_content, item.content], "null"),
            _ => return None,
        };
        edits.extend(
            fields
                .iter()
                .flatten()
                .filter(|field| field.get().len() > 4096)
                .map(|&field| (field, replacement)),
        );
    }

    edits.sort_unstable_by_key(|(raw, _)| raw.get().as_ptr() as usize);
    let len = edits.iter().fold(line.len(), |len, (raw, replacement)| {
        len - raw.get().len() + replacement.len()
    });
    if len > MAX_RECORD_BYTES {
        return None;
    }
    let mut compact = Vec::with_capacity(len);
    let mut pos = 0;
    for (raw, replacement) in edits {
        let start = raw.get().as_ptr() as usize - line.as_ptr() as usize;
        compact.extend_from_slice(&line.as_bytes()[pos..start]);
        compact.extend_from_slice(replacement.as_bytes());
        pos = start + raw.get().len();
    }
    compact.extend_from_slice(&line.as_bytes()[pos..]);
    Some(compact)
}
