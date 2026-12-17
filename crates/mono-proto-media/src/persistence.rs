use crate::collections::{HashMap, HashMapExt, HashSet, HashSetExt};
use crate::media::{MediaIndex, MediaRef};

pub fn media_key(chat_id: i64, message_id: i32) -> String {
    let mut c_buf = itoa::Buffer::new();
    let mut m_buf = itoa::Buffer::new();
    let c = c_buf.format(chat_id);
    let m = m_buf.format(message_id);
    let mut out = String::with_capacity(c.len() + 1 + m.len());
    out.push_str(c);
    out.push(':');
    out.push_str(m);
    out
}

#[cfg_attr(feature = "hotpath", hotpath::measure)]
pub fn media_from_index(index: &MediaIndex) -> HashMap<String, MediaRef> {
    let mut out = HashMap::with_capacity(index.len());
    for ((chat, message), media) in index {
        if let Some(stored) = crate::media::persisted_media_entry(*message, media) {
            out.insert(media_key(*chat, *message), stored);
        }
    }
    out
}

#[cfg_attr(feature = "hotpath", hotpath::measure)]
pub fn media_order_from_index(index: &MediaIndex) -> Vec<String> {
    index
        .iter()
        .filter(|((_, message), media)| crate::media::session_media_kept(*message, media))
        .map(|((chat, message), _)| media_key(*chat, *message))
        .collect()
}

/// Project the stored entries and their order together with one key formatting pass.
#[cfg_attr(feature = "hotpath", hotpath::measure)]
pub fn media_and_order_from_index(index: &MediaIndex) -> (HashMap<String, MediaRef>, Vec<String>) {
    let mut entries = HashMap::with_capacity(index.len());
    let mut order = Vec::with_capacity(index.len());
    for ((chat, message), media) in index {
        if let Some(stored) = crate::media::persisted_media_entry(*message, media) {
            let key = media_key(*chat, *message);
            order.push(key.clone());
            entries.insert(key, stored);
        }
    }
    (entries, order)
}

#[cfg(test)]
#[path = "../tests/unit/persistence_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "../tests/unit/native_bench.rs"]
mod native_bench;

pub fn media_into_index(mut map: HashMap<String, MediaRef>, order: Vec<String>) -> MediaIndex {
    let mut ordered = Vec::with_capacity(order.len());
    for key in order {
        if let Some(media) = map.remove(&key)
            && let Some(parsed) = parse_media_key(&key)
        {
            ordered.push((parsed, media));
        }
    }
    let mut index = MediaIndex::default();
    index.reserve(map.len() + ordered.len());
    for (key, media) in map {
        if let Some(parsed) = parse_media_key(&key) {
            index.insert(parsed, media);
        }
    }
    for (parsed, media) in ordered {
        index.insert(parsed, media);
    }
    crate::media::bound_media_index(&mut index);
    index
}

pub fn media_to_index(map: &HashMap<String, MediaRef>, order: &[String]) -> MediaIndex {
    let mut index = MediaIndex::default();
    let listed: HashSet<&str> = order.iter().map(String::as_str).collect();
    for (key, media) in map {
        if !listed.contains(key.as_str()) {
            insert_parsed(&mut index, key, media);
        }
    }
    for key in order {
        if let Some(media) = map.get(key) {
            insert_parsed(&mut index, key, media);
        }
    }
    crate::media::bound_media_index(&mut index);
    index
}

fn parse_media_key(key: &str) -> Option<(i64, i32)> {
    let mut parts = key.splitn(2, ':');
    let chat = parts.next().and_then(|s| s.parse().ok())?;
    let message = parts.next().and_then(|s| s.parse().ok())?;
    Some((chat, message))
}

fn insert_parsed(index: &mut MediaIndex, key: &str, media: &MediaRef) {
    if let Some(parsed) = parse_media_key(key) {
        index.insert(parsed, media.clone());
    }
}
