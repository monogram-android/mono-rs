use mono_proto::latest::api::{
    InputPeer, InputPeerSelfConstructor, Message, MessagesGetRichMessageRequest, MessagesMessages,
    RichMessage,
};
use mono_proto_session::Snapshot;
use std::{
    collections::HashSet,
    time::{Duration, Instant},
};

use super::{history::message_rows, message_map::format_rich_message};
use crate::peers::{self, CachedPeer, peer_chat_id};
use crate::{MessageDto, MtprotoError, api_invoke, media, rpc};

pub(crate) fn partial_messages(response: &MessagesMessages) -> HashSet<(i64, i32)> {
    message_rows(response)
        .filter_map(|row| {
            let Message::Message(message) = row else {
                return None;
            };
            let RichMessage::RichMessage(rich) = message.rich_message.as_deref()?;
            rich.part
                .is_some()
                .then(|| (peer_chat_id(&message.peer_id), message.id))
        })
        .collect()
}

pub(crate) fn fill_rich_text(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &crate::HashMap<i64, CachedPeer>,
    user_id: Option<i64>,
    partial: &HashSet<(i64, i32)>,
    dtos: &mut [MessageDto],
) {
    let candidates = dtos.iter_mut().filter(|dto| {
        partial.contains(&(dto.chat_id, dto.id))
            || (dto.media_kind.as_deref() == Some("unsupported")
                && dto.text.as_ref().is_none_or(|text| text.is_empty()))
    });
    let started = Instant::now();
    for dto in candidates.take(3) {
        // Budget one second for each request and stop starting new work after the first second.
        if started.elapsed() >= Duration::from_secs(1) {
            break;
        }
        let fetched = rpc::with_rpc_timeout_secs(1, || {
            fetch_rich_text(snapshot, api_id, peers, user_id, dto)
        });
        if let Ok(Some(formatted)) = fetched {
            dto.is_rich = Some(true);
            dto.text = Some(formatted.text);
            dto.entities_json = (!formatted.entities.is_empty())
                .then(|| serde_json::to_string(formatted.entities.as_slice()).ok())
                .flatten();
            if dto.media_kind.as_deref() == Some("unsupported") {
                dto.media_kind = None;
            }
        }
    }
}

fn fetch_rich_text(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &crate::HashMap<i64, CachedPeer>,
    user_id: Option<i64>,
    dto: &MessageDto,
) -> Result<Option<media::FormattedText>, MtprotoError> {
    let peer = if user_id == Some(dto.chat_id) {
        InputPeer::InputPeerSelf(InputPeerSelfConstructor {})
    } else {
        peers::input_peer_from_cached(peers::require_usable_peer(peers, dto.chat_id)?)
    };
    let response: MessagesMessages = api_invoke::invoke_api(
        snapshot,
        api_id,
        MessagesGetRichMessageRequest {
            peer: Box::new(peer),
            id: dto.id,
        },
    )?;
    Ok(complete_rich_text(&response, dto))
}

pub(super) fn complete_rich_text(
    response: &MessagesMessages,
    dto: &MessageDto,
) -> Option<media::FormattedText> {
    message_rows(response).find_map(|row| {
        let Message::Message(message) = row else {
            return None;
        };
        if message.id != dto.id
            || peer_chat_id(&message.peer_id) != dto.chat_id
            || message.edit_date.map(i64::from) != dto.edit_revision()
            || message.noforwards.is_some() != dto.noforwards
            || message.ttl_period.is_some()
        {
            return None;
        }
        let rich = message.rich_message.as_deref()?;
        let RichMessage::RichMessage(body) = rich;
        if body.part.is_some() {
            return None;
        }
        format_rich_message(rich)
    })
}
