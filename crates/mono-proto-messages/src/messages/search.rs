use crate::HashMap;

use mono_proto::latest::api::{
    InputMessagesFilterChatPhotosConstructor, InputMessagesFilterDocumentConstructor,
    InputMessagesFilterEmptyConstructor, InputMessagesFilterGifConstructor,
    InputMessagesFilterMusicConstructor, InputMessagesFilterPhotoVideoConstructor,
    InputMessagesFilterPhotosConstructor, InputMessagesFilterPinnedConstructor,
    InputMessagesFilterUrlConstructor, InputMessagesFilterVideoConstructor,
    InputMessagesFilterVoiceConstructor, InputPeer, MessagesFilter,
    MessagesGetSearchCountersRequest, MessagesSearchCounter, MessagesSearchRequest, Vector,
    VectorConstructor,
};
use mono_proto_session::Snapshot;

use crate::api_invoke;
use crate::media::MediaIndex;
use crate::peers::{self, CachedPeer, input_peer_from_cached};
use crate::{MessageDto, MtprotoError};

pub fn clamp_search_limit(limit: i32) -> i32 {
    limit.clamp(1, 100)
}

/// `messages.search` filter names used by UniFFI. Unknown → empty.
/// https://core.telegram.org/type/MessagesFilter
pub fn messages_filter(kind: &str) -> MessagesFilter {
    match kind {
        "photo_video" => MessagesFilter::InputMessagesFilterPhotoVideo(
            InputMessagesFilterPhotoVideoConstructor {},
        ),
        "document" => {
            MessagesFilter::InputMessagesFilterDocument(InputMessagesFilterDocumentConstructor {})
        }
        "url" => MessagesFilter::InputMessagesFilterUrl(InputMessagesFilterUrlConstructor {}),
        "gif" => MessagesFilter::InputMessagesFilterGif(InputMessagesFilterGifConstructor {}),
        "voice" => MessagesFilter::InputMessagesFilterVoice(InputMessagesFilterVoiceConstructor {}),
        "music" => MessagesFilter::InputMessagesFilterMusic(InputMessagesFilterMusicConstructor {}),
        "photos" => {
            MessagesFilter::InputMessagesFilterPhotos(InputMessagesFilterPhotosConstructor {})
        }
        "videos" => {
            MessagesFilter::InputMessagesFilterVideo(InputMessagesFilterVideoConstructor {})
        }
        "chat_photos" => MessagesFilter::InputMessagesFilterChatPhotos(
            InputMessagesFilterChatPhotosConstructor {},
        ),
        "pinned" => {
            MessagesFilter::InputMessagesFilterPinned(InputMessagesFilterPinnedConstructor {})
        }
        _ => MessagesFilter::InputMessagesFilterEmpty(InputMessagesFilterEmptyConstructor {}),
    }
}

/// Stable filter key mirroring [`messages_filter`]; unusable filters map to `None`.
pub fn messages_filter_key(filter: &MessagesFilter) -> Option<&'static str> {
    Some(match filter {
        MessagesFilter::InputMessagesFilterPhotoVideo(_) => "photo_video",
        MessagesFilter::InputMessagesFilterDocument(_) => "document",
        MessagesFilter::InputMessagesFilterUrl(_) => "url",
        MessagesFilter::InputMessagesFilterGif(_) => "gif",
        MessagesFilter::InputMessagesFilterVoice(_) => "voice",
        MessagesFilter::InputMessagesFilterMusic(_) => "music",
        MessagesFilter::InputMessagesFilterPhotos(_) => "photos",
        MessagesFilter::InputMessagesFilterVideo(_) => "videos",
        MessagesFilter::InputMessagesFilterChatPhotos(_) => "chat_photos",
        MessagesFilter::InputMessagesFilterPinned(_) => "pinned",
        _ => return None,
    })
}

/// `messages.getSearchCounters` — result counts per filter, as compact JSON
/// `{"photo_video":{"count":12,"inexact":false}, ...}`.
/// https://core.telegram.org/method/messages.getSearchCounters
pub fn get_search_counters(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &HashMap<i64, CachedPeer>,
    chat_id: i64,
    filters: &[String],
) -> Result<String, MtprotoError> {
    let cached = peers::require_usable_peer(peers, chat_id)?;
    let items: Vec<Box<MessagesFilter>> = filters
        .iter()
        .map(|name| Box::new(messages_filter(name)))
        .collect();
    if items.is_empty() {
        return Ok("{}".to_string());
    }
    let request = MessagesGetSearchCountersRequest {
        flags: 0,
        peer: Box::new(input_peer_from_cached(cached)),
        saved_peer_id: None,
        top_msg_id: None,
        filters: Box::new(Vector::Vector(VectorConstructor {
            field_0: items.len() as u32,
            field_1: items,
        })),
    };
    let response: Vector<MessagesSearchCounter> =
        api_invoke::invoke_api(snapshot, api_id, request)?;
    let Vector::Vector(list) = response;
    let mut out = serde_json::Map::new();
    for counter in list.field_1 {
        let MessagesSearchCounter::MessagesSearchCounter(value) = counter;
        let Some(key) = messages_filter_key(&value.filter) else {
            continue;
        };
        out.insert(
            key.to_string(),
            serde_json::json!({ "count": value.count, "inexact": value.inexact.is_some() }),
        );
    }
    Ok(serde_json::Value::Object(out).to_string())
}

pub fn search_messages(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &mut HashMap<i64, CachedPeer>,
    media_index: &mut MediaIndex,
    chat_id: i64,
    query: &str,
    limit: i32,
) -> Result<Vec<MessageDto>, MtprotoError> {
    search_messages_with_filter(
        snapshot,
        api_id,
        peers,
        media_index,
        chat_id,
        query,
        0,
        0,
        limit,
        messages_filter(""),
    )
}

/// `messages.search` with a named filter and history offsets.
/// https://core.telegram.org/method/messages.search
/// https://core.telegram.org/api/offsets
pub fn search_messages_filtered(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &mut HashMap<i64, CachedPeer>,
    media_index: &mut MediaIndex,
    chat_id: i64,
    query: &str,
    filter: &str,
    offset_id: i32,
    add_offset: i32,
    limit: i32,
) -> Result<Vec<MessageDto>, MtprotoError> {
    search_messages_with_filter(
        snapshot,
        api_id,
        peers,
        media_index,
        chat_id,
        query,
        offset_id,
        add_offset,
        limit,
        messages_filter(filter),
    )
}

/// `messages.search` with `inputMessagesFilterPinned`.
/// https://core.telegram.org/api/pin
pub fn get_pinned_messages(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &mut HashMap<i64, CachedPeer>,
    media_index: &mut MediaIndex,
    chat_id: i64,
    limit: i32,
) -> Result<Vec<MessageDto>, MtprotoError> {
    search_messages_with_filter(
        snapshot,
        api_id,
        peers,
        media_index,
        chat_id,
        "",
        0,
        0,
        limit,
        messages_filter("pinned"),
    )
}

pub fn search_messages_page(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &mut HashMap<i64, CachedPeer>,
    media_index: &mut MediaIndex,
    chat_id: i64,
    query: &str,
    filter: &str,
    offset_id: i32,
    add_offset: i32,
    limit: i32,
) -> Result<crate::dto_types::MessagesPageDto, MtprotoError> {
    search_messages_page_in_topic(
        snapshot,
        api_id,
        peers,
        media_index,
        chat_id,
        0,
        query,
        filter,
        offset_id,
        add_offset,
        limit,
    )
}

pub fn search_messages_page_in_topic(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &mut HashMap<i64, CachedPeer>,
    media_index: &mut MediaIndex,
    chat_id: i64,
    topic_id: i32,
    query: &str,
    filter: &str,
    offset_id: i32,
    add_offset: i32,
    limit: i32,
) -> Result<crate::dto_types::MessagesPageDto, MtprotoError> {
    let (messages, total_count) = search_with_scope(
        snapshot,
        api_id,
        peers,
        media_index,
        chat_id,
        topic_id,
        query,
        offset_id,
        add_offset,
        limit,
        messages_filter(filter),
    )?;
    Ok(crate::dto_types::MessagesPageDto {
        messages,
        total_count,
    })
}

pub fn search_messages_with_filter(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &mut HashMap<i64, CachedPeer>,
    media_index: &mut MediaIndex,
    chat_id: i64,
    query: &str,
    offset_id: i32,
    add_offset: i32,
    limit: i32,
    filter: MessagesFilter,
) -> Result<Vec<MessageDto>, MtprotoError> {
    Ok(search_messages_with_filter_and_count(
        snapshot,
        api_id,
        peers,
        media_index,
        chat_id,
        query,
        offset_id,
        add_offset,
        limit,
        filter,
    )?
    .0)
}

pub fn search_messages_with_filter_and_count(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &mut HashMap<i64, CachedPeer>,
    media_index: &mut MediaIndex,
    chat_id: i64,
    query: &str,
    offset_id: i32,
    add_offset: i32,
    limit: i32,
    filter: MessagesFilter,
) -> Result<(Vec<MessageDto>, i32), MtprotoError> {
    search_with_scope(
        snapshot,
        api_id,
        peers,
        media_index,
        chat_id,
        0,
        query,
        offset_id,
        add_offset,
        limit,
        filter,
    )
}

fn search_with_scope(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &mut HashMap<i64, CachedPeer>,
    media_index: &mut MediaIndex,
    chat_id: i64,
    topic_id: i32,
    query: &str,
    offset_id: i32,
    add_offset: i32,
    limit: i32,
    filter: MessagesFilter,
) -> Result<(Vec<MessageDto>, i32), MtprotoError> {
    let cached = peers::require_usable_peer(peers, chat_id)?;
    let shared_media = topic_id == 0 && query.is_empty()
        && matches!(filter, MessagesFilter::InputMessagesFilterPhotoVideo(_) | MessagesFilter::InputMessagesFilterGif(_));
    let request = search_request(
        input_peer_from_cached(cached),
        topic_id,
        query,
        offset_id,
        add_offset,
        limit,
        filter,
    );
    let response: mono_proto::latest::api::MessagesMessages =
        api_invoke::invoke_api(snapshot, api_id, request)?;
    let (dtos, _, total_count) = if shared_media {
        crate::dialogs::map_shared_media_page(response, peers, media_index, chat_id)?
    } else {
        crate::dialogs::dtos_from_messages_page(response, peers, media_index)?
    };
    Ok((dtos, total_count))
}

fn search_request(
    peer: InputPeer,
    topic_id: i32,
    query: &str,
    offset_id: i32,
    add_offset: i32,
    limit: i32,
    filter: MessagesFilter,
) -> MessagesSearchRequest {
    let top_msg_id = (topic_id > 0).then_some(topic_id);
    MessagesSearchRequest {
        flags: if top_msg_id.is_some() {
            MessagesSearchRequest::TOP_MSG_ID_FLAG
        } else {
            0
        },
        peer: Box::new(peer),
        q: query.to_string(),
        from_id: None,
        saved_peer_id: None,
        saved_reaction: None,
        top_msg_id,
        filter: Box::new(filter),
        min_date: 0,
        max_date: 0,
        offset_id,
        add_offset,
        limit: clamp_search_limit(limit),
        max_id: 0,
        min_id: 0,
        hash: 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mono_proto::codec::{Boxed, Decoder, Encoder, Limits, TlDecode};
    use mono_proto::latest::api::InputPeerChannelConstructor;

    #[test]
    fn search_requests_encode_forum_topic_including_general() {
        for (topic_id, expected) in [(0, None), (1, Some(1)), (42, Some(42))] {
            let request = search_request(
                InputPeer::InputPeerChannel(InputPeerChannelConstructor {
                    channel_id: 17,
                    access_hash: 23,
                }),
                topic_id,
                "query",
                25,
                -2,
                40,
                messages_filter("photos"),
            );
            let mut wire = Encoder::new();
            request.encode_boxed(&mut wire).unwrap();
            let bytes = wire.into_bytes();
            let mut wire = Decoder::new(&bytes, Limits::default()).unwrap();
            assert_eq!(u32::decode(&mut wire).unwrap(), MessagesSearchRequest::ID);
            let decoded = MessagesSearchRequest::decode(&mut wire).unwrap();
            assert_eq!(decoded.top_msg_id, expected);
            assert_eq!(decoded.peer, request.peer);
            assert_eq!(decoded.q, "query");
            assert_eq!(decoded.filter, request.filter);
            assert_eq!(
                (decoded.offset_id, decoded.add_offset, decoded.limit),
                (25, -2, 40)
            );
        }
    }
}
