use mono_proto::latest::api::{
    InputPeer, InputPeerSelfConstructor, Message, MessagesGetRichMessageRequest, MessagesMessages,
    RichMessage,
};
use mono_proto_session::Snapshot;
use std::collections::HashSet;
use std::time::{Duration, Instant};

use super::{history::message_rows, message_map::format_rich_message};
use crate::peers::{self, CachedPeer, peer_chat_id};
use crate::{MessageDto, MtprotoError, api_invoke, media};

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
    let Some(dto) = dtos.iter_mut().find(|dto| {
        partial.contains(&(dto.chat_id, dto.id))
            || (dto.media_kind.as_deref() == Some("unsupported")
                && dto.text.as_ref().is_none_or(|text| text.is_empty()))
    }) else {
        return;
    };
    let perf = mono_proto_runtime::perf::recording_epoch().map(|epoch| (epoch, Instant::now()));
    let fetched =
        mono_proto_runtime::rpc_timeout::with_reuse_budget(Duration::from_millis(700), || {
            fetch_rich_text(snapshot, api_id, peers, user_id, dto)
        });
    if let Some((epoch, start)) = perf {
        let op = match &fetched {
            Ok(Some(_)) => "history.rich_top_up.completed",
            Ok(None) => "history.rich_top_up.no_complete_body",
            Err(_) => "history.rich_top_up.unavailable",
        };
        mono_proto_runtime::perf::record_for_epoch(epoch, op, start.elapsed().as_micros() as u64);
    }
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

fn fetch_rich_text(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &crate::HashMap<i64, CachedPeer>,
    user_id: Option<i64>,
    dto: &MessageDto,
) -> Result<Option<media::FormattedText>, MtprotoError> {
    let response = fetch_rich_response(snapshot, api_id, peers, user_id, dto.chat_id, dto.id)?;
    Ok(complete_rich_text(&response, dto))
}

fn fetch_rich_response(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &crate::HashMap<i64, CachedPeer>,
    user_id: Option<i64>,
    chat_id: i64,
    message_id: i32,
) -> Result<MessagesMessages, MtprotoError> {
    let peer = if user_id == Some(chat_id) {
        InputPeer::InputPeerSelf(InputPeerSelfConstructor {})
    } else {
        peers::input_peer_from_cached(peers::require_usable_peer(peers, chat_id)?)
    };
    api_invoke::invoke_api(
        snapshot,
        api_id,
        MessagesGetRichMessageRequest {
            peer: Box::new(peer),
            id: message_id,
        },
    )
}

/// Read a complete outgoing rich document for an editor. The returned tree
/// retains its block hierarchy and the wire photo and document references.
pub fn fetch_editable_rich_document(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &crate::HashMap<i64, CachedPeer>,
    user_id: Option<i64>,
    chat_id: i64,
    message_id: i32,
    revision: i64,
) -> Result<Option<RichMessage>, MtprotoError> {
    if chat_id == 0 || message_id <= 0 || revision <= 0 {
        return Err(MtprotoError::Message("invalid rich edit source".into()));
    }
    let response = fetch_rich_response(snapshot, api_id, peers, user_id, chat_id, message_id)?;
    Ok(editable_rich_document(&response, chat_id, message_id, revision).cloned())
}

pub(super) fn editable_rich_document(
    response: &MessagesMessages,
    chat_id: i64,
    message_id: i32,
    revision: i64,
) -> Option<&RichMessage> {
    complete_rich_document(response, chat_id, message_id, |message| {
        i64::from(message.edit_date.unwrap_or(message.date)) == revision
            && message.out.is_some()
            && message.fwd_from.is_none()
            && message.via_bot_id.is_none()
    })
}

pub(super) fn complete_rich_text(
    response: &MessagesMessages,
    dto: &MessageDto,
) -> Option<media::FormattedText> {
    complete_rich_document(response, dto.chat_id, dto.id, |message| {
        message.edit_date.map(i64::from) == dto.edit_revision()
            && message.noforwards.is_some() == dto.noforwards
    })
    .and_then(format_rich_message)
}

fn complete_rich_document(
    response: &MessagesMessages,
    chat_id: i64,
    message_id: i32,
    accepts: impl Fn(&mono_proto::latest::api::MessageConstructor) -> bool,
) -> Option<&RichMessage> {
    message_rows(response).find_map(|row| {
        let Message::Message(message) = row else {
            return None;
        };
        if message.id != message_id
            || peer_chat_id(&message.peer_id) != chat_id
            || message.ttl_period.is_some()
            || !accepts(message)
        {
            return None;
        }
        let rich = message.rich_message.as_deref()?;
        let RichMessage::RichMessage(body) = rich;
        if body.part.is_some() {
            return None;
        }
        Some(rich)
    })
}
