//! https://core.telegram.org/constructor/emojiStatus
//! https://core.telegram.org/constructor/emojiStatusCollectible

use mono_proto::latest::api::EmojiStatus;

pub fn emoji_status_document_id(status: Option<&EmojiStatus>) -> Option<i64> {
    emoji_status_parts(status).map(|(document_id, _)| document_id)
}

pub fn emoji_status_parts(status: Option<&EmojiStatus>) -> Option<(i64, Option<i64>)> {
    let (document_id, until) = match status? {
        EmojiStatus::EmojiStatus(value) => (value.document_id, value.until),
        EmojiStatus::EmojiStatusCollectible(value) => (value.document_id, value.until),
        _ => return None,
    };
    let now = unix_now();
    let until = until.map(i64::from);
    (document_id != 0 && until.is_none_or(|until| until > now)).then_some((document_id, until))
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
#[path = "../tests/unit/emoji_status_tests.rs"]
mod tests;
