//! Images in a harness's records become one line of text before they are
//! stored.
//!
//! A harness that reads an image file writes the whole file into its record,
//! base64-encoded. Kept, it is bytes nobody reads on a phone, it is carried to
//! every device, and it counts against the channel's cap in the trace store.
//! What the operator needs to know is that an image was read, what kind and
//! how large, and that sentence is what replaces it.
//!
//! The shapes matched are Claude Code's, as measured for an image `Read`:
//!
//! - an `image` content block with an inline base64 `source`, either directly
//!   in `message.content` or inside the `content` array of a `tool_result`
//!   block there. Every intake carries this one: the resident's own live line,
//!   a sub-agent's forwarded line, a sub-agent transcript line, and the
//!   imported record (which carries the transcript line's `message` whole).
//! - a top-level `tool_use_result` of type `image`, whose `file.base64` is the
//!   same image a second time. Only the resident's own live line has it; its
//!   other fields (media type, original size, dimensions) are kept. A
//!   transcript line spells the same field `toolUseResult`, and it is treated
//!   the same way.
//!
//! The same function cleans the records of a found conversation, read straight
//! from the harness's transcript for a phone, before a page is budgeted.
//!
//! Everything else in a record is left as it is, and a record with no image
//! is returned unchanged. A Codex record has no `message` and passes through.

/// The longest image subtype shown by name. Longer, or anything outside
/// `[a-z0-9.+-]`, reads as "image": the sentence is for a person, and a media
/// type is a field the harness copied from the file, not one it checked.
const MAX_SUBTYPE: usize = 16;

/// `record` with every image replaced by its placeholder sentence.
pub fn without_images(mut record: serde_json::Value) -> serde_json::Value {
    if let Some(content) = record
        .get_mut("message")
        .and_then(|m| m.get_mut("content"))
        .and_then(serde_json::Value::as_array_mut)
    {
        for block in content.iter_mut() {
            if block.get("type").and_then(serde_json::Value::as_str) == Some("tool_result") {
                if let Some(inner) = block
                    .get_mut("content")
                    .and_then(serde_json::Value::as_array_mut)
                {
                    inner.iter_mut().for_each(replace_image_block);
                }
            } else {
                replace_image_block(block);
            }
        }
    }
    for key in ["tool_use_result", "toolUseResult"] {
        if let Some(result) = record
            .get_mut(key)
            .and_then(serde_json::Value::as_object_mut)
        {
            if result.get("type").and_then(serde_json::Value::as_str) == Some("image") {
                if let Some(file) = result
                    .get_mut("file")
                    .and_then(serde_json::Value::as_object_mut)
                {
                    file.remove("base64");
                }
            }
        }
    }
    record
}

/// Replaces `block` with a text block naming it, when it is an inline base64
/// image; leaves anything else alone.
fn replace_image_block(block: &mut serde_json::Value) {
    if block.get("type").and_then(serde_json::Value::as_str) != Some("image") {
        return;
    }
    let source = &block["source"];
    if source.get("type").and_then(serde_json::Value::as_str) != Some("base64") {
        return;
    }
    let data = source
        .get("data")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    let padding = data.bytes().rev().take_while(|&b| b == b'=').count().min(2);
    let text = image_placeholder(
        source.get("media_type").and_then(serde_json::Value::as_str),
        data.len(),
        padding,
    );
    *block = serde_json::json!({"type": "text", "text": text});
}

/// `Image (<type>, <size> KB) not shown.` for an image whose base64 is
/// `base64_len` characters long and ends in `padding` `=` signs.
///
/// The size is the decoded size, rounded half up to whole KB and never shown
/// as nothing: an image was there. A length that is not a multiple of four is
/// not well-formed base64, and is read as three quarters of itself rather than
/// refused, since the sentence only needs to be about right.
pub fn image_placeholder(media_type: Option<&str>, base64_len: usize, padding: usize) -> String {
    let subtype = media_type
        .and_then(|m| m.strip_prefix("image/"))
        .filter(|s| {
            (1..=MAX_SUBTYPE).contains(&s.len())
                && s.bytes().all(|b| {
                    b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'+' | b'-')
                })
        })
        .unwrap_or("image");
    let bytes = if base64_len.is_multiple_of(4) {
        (base64_len / 4 * 3).saturating_sub(padding.min(2))
    } else {
        base64_len * 3 / 4
    };
    let kb = ((bytes + 512) / 1024).max(1);
    format!("Image ({subtype}, {kb} KB) not shown.")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Base64 of `bytes` decoded bytes: `=`-padded to a multiple of four, as
    /// the harness writes it. Only the length and the padding are read.
    fn b64(bytes: usize) -> String {
        let mut s = "A".repeat(bytes.div_ceil(3) * 4);
        let padding = (3 - bytes % 3) % 3;
        s.truncate(s.len() - padding);
        s.push_str(&"=".repeat(padding));
        s
    }

    fn image(data: &str, media_type: Option<&str>) -> serde_json::Value {
        let mut source = json!({"type": "base64", "data": data});
        if let Some(m) = media_type {
            source["media_type"] = m.into();
        }
        json!({"type": "image", "source": source})
    }

    fn text(t: &str) -> serde_json::Value {
        json!({"type": "text", "text": t})
    }

    #[test]
    fn a_tool_result_image_becomes_its_placeholder_and_the_text_beside_it_stays() {
        let record = json!({"type": "user", "message": {"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": "t1", "content": [
                image(&b64(86_016), Some("image/png")),
                text("beside"),
            ]},
        ]}});
        let out = without_images(record);
        assert_eq!(
            out,
            json!({"type": "user", "message": {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "t1", "content": [
                    text("Image (png, 84 KB) not shown."),
                    text("beside"),
                ]},
            ]}})
        );
    }

    #[test]
    fn a_top_level_image_block_is_replaced_too() {
        let record = json!({"type": "user", "message": {"role": "user", "content": [
            text("look at this"),
            image(&b64(2048), Some("image/jpeg")),
        ]}});
        assert_eq!(
            without_images(record),
            json!({"type": "user", "message": {"role": "user", "content": [
                text("look at this"),
                text("Image (jpeg, 2 KB) not shown."),
            ]}})
        );
    }

    #[test]
    fn the_size_counts_decoded_bytes_and_padding() {
        assert_eq!(
            image_placeholder(Some("image/png"), 4, 2),
            "Image (png, 1 KB) not shown."
        );
        assert_eq!(
            image_placeholder(Some("image/png"), 8, 1),
            "Image (png, 1 KB) not shown."
        );
        assert_eq!(
            image_placeholder(Some("image/png"), 1_368, 0),
            "Image (png, 1 KB) not shown."
        );
        // 1,536 bytes is exactly one and a half KB, which rounds up; one byte
        // of padding less is just under it, and rounds down.
        assert_eq!(
            image_placeholder(Some("image/png"), 2_048, 0),
            "Image (png, 2 KB) not shown."
        );
        assert_eq!(
            image_placeholder(Some("image/png"), 2_048, 1),
            "Image (png, 1 KB) not shown."
        );
        // A length that is not a multiple of four is read as three quarters
        // of itself: 4,099 * 3 / 4 = 3,074 bytes, 3.0 KB.
        assert_eq!(
            image_placeholder(Some("image/png"), 4_099, 0),
            "Image (png, 3 KB) not shown."
        );
        // Nothing at all still reads as something.
        assert_eq!(
            image_placeholder(Some("image/png"), 0, 0),
            "Image (png, 1 KB) not shown."
        );
        // The padding the record carries is counted, at most two: 3,416
        // characters ending in three `=` decode to 2,562 - 2 = 2,560 bytes,
        // exactly 2.5 KB, which rounds up; a third `=` counted would round
        // down.
        assert_eq!(
            image_placeholder(Some("image/png"), 3_416, 3),
            "Image (png, 3 KB) not shown."
        );
        let record = json!({"message": {"content": [image(&format!("{}===", "A".repeat(3_413)), Some("image/png"))]}});
        assert_eq!(
            without_images(record)["message"]["content"][0]["text"],
            "Image (png, 3 KB) not shown."
        );
        let record = json!({"message": {"content": [image(&b64(1_536), Some("image/png"))]}});
        assert_eq!(
            without_images(record)["message"]["content"][0]["text"],
            "Image (png, 2 KB) not shown."
        );
    }

    #[test]
    fn an_odd_media_type_reads_as_image() {
        assert_eq!(
            image_placeholder(Some("image/svg+xml;x"), 4, 0),
            "Image (image, 1 KB) not shown."
        );
        assert_eq!(
            image_placeholder(None, 4, 0),
            "Image (image, 1 KB) not shown."
        );
        assert_eq!(
            image_placeholder(Some("image/"), 4, 0),
            "Image (image, 1 KB) not shown."
        );
        assert_eq!(
            image_placeholder(Some("image/PNG"), 4, 0),
            "Image (image, 1 KB) not shown."
        );
        assert_eq!(
            image_placeholder(Some("text/png"), 4, 0),
            "Image (image, 1 KB) not shown."
        );
        assert_eq!(
            image_placeholder(Some("image/abcdefghijklmnopq"), 4, 0),
            "Image (image, 1 KB) not shown."
        );
        assert_eq!(
            image_placeholder(Some("image/abcdefghijklmnop"), 4, 0),
            "Image (abcdefghijklmnop, 1 KB) not shown."
        );
        assert_eq!(
            image_placeholder(Some("image/svg+xml"), 4, 0),
            "Image (svg+xml, 1 KB) not shown."
        );
        // Through the record: no media type, and a data string that is not
        // a multiple of four, still become a placeholder and keep the record.
        let record = json!({"type": "user", "message": {"content": [
            {"type": "tool_result", "content": [image("AAAAAAA", None)]},
        ]}});
        assert_eq!(
            without_images(record),
            json!({"type": "user", "message": {"content": [
                {"type": "tool_result", "content": [text("Image (image, 1 KB) not shown.")]},
            ]}})
        );
    }

    #[test]
    fn a_string_tool_result_and_a_record_with_no_image_are_unchanged() {
        let string_result = json!({"type": "user", "message": {"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": "t1", "content": "plain output"},
        ]}});
        assert_eq!(without_images(string_result.clone()), string_result);
        let no_image = json!({"type": "assistant", "message": {"role": "assistant", "content": [
            text("hello"), {"type": "tool_use", "name": "Read", "input": {"file_path": "a.png"}},
        ]}});
        assert_eq!(without_images(no_image.clone()), no_image);
        let string_content = json!({"type": "user", "message": {"content": "typed words"}});
        assert_eq!(without_images(string_content.clone()), string_content);
        // An image that is not inline base64 is not this shape.
        let by_url = json!({"message": {"content": [
            {"type": "image", "source": {"type": "url", "url": "https://example.invalid/a.png"}},
        ]}});
        assert_eq!(without_images(by_url.clone()), by_url);
        // A top-level result of another type keeps everything.
        let other_result = json!({"type": "user", "tool_use_result": {"type": "text", "file": {"base64": "AAAA"}}});
        assert_eq!(without_images(other_result.clone()), other_result);
        assert_eq!(without_images(json!(null)), json!(null));
        assert_eq!(without_images(json!("text")), json!("text"));
    }

    #[test]
    fn a_codex_record_is_unchanged() {
        let record = json!({
            "threadId": "thr_1",
            "turnId": "turn_1",
            "item": {"type": "commandExecution", "id": "item_1", "command": "ls",
                "aggregatedOutput": "image.png\n", "status": "completed"},
        });
        assert_eq!(without_images(record.clone()), record);
    }

    #[test]
    fn the_live_tool_use_result_loses_its_base64_and_keeps_the_rest() {
        let record = json!({
            "type": "user",
            "message": {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "t1", "content": [image(&b64(75), Some("image/png"))]},
            ]},
            "tool_use_result": {"type": "image", "file": {
                "base64": b64(75), "type": "image/png", "originalSize": 75,
                "dimensions": {"originalWidth": 8, "originalHeight": 8},
            }},
        });
        let out = without_images(record);
        assert_eq!(
            out["tool_use_result"],
            json!({"type": "image", "file": {
                "type": "image/png", "originalSize": 75,
                "dimensions": {"originalWidth": 8, "originalHeight": 8},
            }})
        );
        assert_eq!(
            out["message"]["content"][0]["content"][0],
            text("Image (png, 1 KB) not shown.")
        );
    }

    #[test]
    fn the_transcript_spelling_tool_use_result_loses_its_base64_too() {
        let record = json!({
            "type": "user",
            "message": {"role": "user", "content": [text("beside")]},
            "toolUseResult": {"type": "image", "file": {
                "base64": b64(75), "type": "image/png", "originalSize": 75,
            }},
        });
        let out = without_images(record);
        assert_eq!(
            out["toolUseResult"],
            json!({"type": "image", "file": {"type": "image/png", "originalSize": 75}})
        );
        assert_eq!(out["message"]["content"][0], text("beside"));

        let other =
            json!({"type": "user", "toolUseResult": {"type": "text", "file": {"base64": "AAAA"}}});
        assert_eq!(without_images(other.clone()), other);
    }
}
