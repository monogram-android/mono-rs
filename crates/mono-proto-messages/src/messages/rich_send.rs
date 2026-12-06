use mono_proto::latest::api::*;
use mono_proto_session::Snapshot;

use crate::media::MediaIndex;
use crate::peers::{self, CachedPeer, input_peer_from_cached, vector_boxed_items, vector_items};
use crate::{HashMap, MtprotoError, OutgoingMessageResult, SendOptions, api_invoke};

use super::send::{input_reply_to_thread, map_and_enqueue_send, send_message_request};

pub(crate) fn validate_document(document: &InputRichMessage) -> Result<(), MtprotoError> {
    let empty = match document {
        InputRichMessage::InputRichMessage(document) => vector_items(&document.blocks).is_empty(),
        InputRichMessage::InputRichMessageMarkdown(document) => document.markdown.trim().is_empty(),
        InputRichMessage::InputRichMessageHtml(document) => document.html.trim().is_empty(),
    };
    if empty {
        return Err(MtprotoError::Message("rich document is empty".into()));
    }
    Ok(())
}

pub fn send_rich(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &HashMap<i64, CachedPeer>,
    media: &mut MediaIndex,
    chat_id: i64,
    reply_to: i32,
    thread_id: i32,
    random_id: i64,
    document: &InputRichMessage,
    options: &SendOptions,
) -> Result<OutgoingMessageResult, MtprotoError> {
    let cached = peers::require_usable_peer(peers, chat_id)?;
    let request = send_request(
        input_peer_from_cached(cached),
        reply_to,
        thread_id,
        random_id,
        document,
        options,
    )?;
    let updates: Updates = api_invoke::invoke_api(snapshot, api_id, request)?;
    let short = matches!(updates, Updates::UpdateShortSentMessage(_));
    // Short acknowledgments carry the id and date. Reuse the received-page formatter
    // for the immediate display of blocks until the full server history arrives.
    let preview = if short {
        match document {
            InputRichMessage::InputRichMessage(document) => Some(
                crate::media_page::page_blocks_formatted(vector_boxed_items(&document.blocks)),
            ),
            _ => None,
        }
    } else {
        None
    };
    let mut result = map_and_enqueue_send(
        snapshot.dc_id,
        updates,
        chat_id,
        preview.as_ref().map_or("", |preview| preview.text.as_str()),
        random_id,
        peers,
        media,
    )?;
    if short && let OutgoingMessageResult::Sent { message } = &mut result {
        message.is_rich = Some(true);
        message.reply_to_msg_id = (reply_to > 0).then_some(reply_to);
        message.reply_to_top_id = (thread_id > 0).then_some(thread_id);
        message.forum_topic = thread_id > 0;
        if let Some(preview) = preview
            && !preview.entities.is_empty()
        {
            message.entities_json = serde_json::to_string(preview.entities.as_slice()).ok();
        }
    }
    Ok(result)
}

fn send_request(
    peer: InputPeer,
    reply_to: i32,
    thread_id: i32,
    random_id: i64,
    document: &InputRichMessage,
    options: &SendOptions,
) -> Result<MessagesSendMessageRequest, MtprotoError> {
    validate_document(document)?;
    options.validate(random_id)?;
    if reply_to < 0 || thread_id < 0 || random_id == 0 {
        return Err(MtprotoError::Message("invalid rich send context".into()));
    }
    let (flags, reply) = input_reply_to_thread(reply_to, thread_id);
    let mut request = send_message_request(
        flags | MessagesSendMessageRequest::RICH_MESSAGE_FLAG,
        Box::new(peer),
        reply,
        String::new(),
        random_id,
        None,
    );
    request.rich_message = Some(Box::new(document.clone()));
    // Draft cleanup is revision-checked by the editor, after the receipt is durable.
    options.apply_text(&mut request);
    Ok(request)
}

pub fn edit_rich(
    snapshot: &mut Snapshot,
    api_id: i32,
    peer: InputPeer,
    message_id: i32,
    document: &InputRichMessage,
) -> Result<(), MtprotoError> {
    let request = edit_request(peer, message_id, document)?;
    let updates: Updates = api_invoke::invoke_api(snapshot, api_id, request)?;
    // Recovery will replay already accepted edits if the response queue is closed.
    let _ = crate::rpc::enqueue_response(snapshot.dc_id, &updates);
    Ok(())
}

fn edit_request(
    peer: InputPeer,
    message_id: i32,
    document: &InputRichMessage,
) -> Result<MessagesEditMessageRequest, MtprotoError> {
    validate_document(document)?;
    if message_id <= 0 {
        return Err(MtprotoError::Message("invalid rich edit target".into()));
    }
    Ok(MessagesEditMessageRequest {
        flags: MessagesEditMessageRequest::RICH_MESSAGE_FLAG,
        no_webpage: None,
        invert_media: None,
        peer: Box::new(peer),
        id: message_id,
        message: None,
        media: None,
        reply_markup: None,
        entities: None,
        schedule_date: None,
        schedule_repeat_period: None,
        quick_reply_shortcut_id: None,
        rich_message: Some(Box::new(document.clone())),
    })
}

#[cfg(test)]
#[path = "../../tests/unit/rich_send_tests.rs"]
mod tests;
