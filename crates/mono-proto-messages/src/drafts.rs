use crate::peers::{peer_chat_id, vector_boxed_items};
use crate::{
    MtprotoError,
    event_types::{CloudDraft, CloudRichDraft},
};
use mono_proto::latest::api::*;

pub fn empty_cloud_draft(chat_id: i64, thread_id: i32) -> CloudDraft {
    CloudDraft {
        chat_id,
        thread_id,
        text: String::new(),
        entities_json: None,
        reply_to_message_id: 0,
        date: 0,
        no_webpage: false,
        has_unsupported_content: false,
        rich_message: None,
    }
}

pub fn drafts_from_updates(updates: &Updates) -> Vec<CloudDraft> {
    let (items, date) = match updates {
        Updates::Updates(value) => (&value.updates, value.date),
        Updates::UpdatesCombined(value) => (&value.updates, value.date),
        Updates::UpdateShort(value) => {
            return match value.update.as_ref() {
                Update::UpdateDraftMessage(draft) => vec![draft_from_update(draft, value.date)],
                _ => Vec::new(),
            };
        }
        _ => return Vec::new(),
    };
    vector_boxed_items(items)
        .filter_map(|update| match update {
            Update::UpdateDraftMessage(draft) => Some(draft_from_update(draft, date)),
            _ => None,
        })
        .collect()
}

pub fn draft_from_update(update: &UpdateDraftMessageConstructor, envelope_date: i32) -> CloudDraft {
    draft_from_wire(
        peer_chat_id(&update.peer),
        update.top_msg_id,
        update.saved_peer_id.is_some(),
        &update.draft,
        envelope_date,
    )
}

pub(crate) fn draft_from_wire(
    chat_id: i64,
    thread: Option<i32>,
    saved_subdialog: bool,
    draft: &DraftMessage,
    envelope_date: i32,
) -> CloudDraft {
    let mut result = CloudDraft {
        chat_id,
        thread_id: thread.unwrap_or(0),
        text: String::new(),
        entities_json: None,
        reply_to_message_id: 0,
        date: envelope_date,
        no_webpage: false,
        has_unsupported_content: saved_subdialog,
        rich_message: None,
    };
    match draft {
        DraftMessage::DraftMessageEmpty(draft) => result.date = draft.date.unwrap_or(envelope_date),
        DraftMessage::DraftMessage(draft) => {
            if let Some(RichMessage::RichMessage(body)) = draft.rich_message.as_deref() {
                match crate::rpc::encode_boxed_bytes(body) {
                    Ok(tl) => {
                        result.rich_message = Some(Box::new(CloudRichDraft {
                            layer: mono_proto::LATEST_API_LAYER,
                            tl,
                        }));
                    }
                    Err(err) => eprintln!("mono-proto.drafts could not retain rich draft: {err}"),
                }
            }
            result.text = draft.message.clone();
            result.date = draft.date;
            result.no_webpage = draft.no_webpage.is_some();
            result.entities_json = draft_entities_json(draft.entities.as_deref());
            let rebuilt =
                crate::message_entities::entities_from_json(result.entities_json.as_deref())
                    .ok()
                    .and_then(|(_, entities)| entities);
            let original_count = draft
                .entities
                .as_ref()
                .map(|items| crate::peers::vector_items(items).len())
                .unwrap_or(0);
            let entities_changed =
                original_count > 0 && draft.entities.as_deref() != rebuilt.as_deref();
            result.has_unsupported_content |= draft.media.is_some()
                || draft.effect.is_some()
                || draft.suggested_post.is_some()
                || draft.rich_message.is_some()
                || draft.invert_media.is_some()
                || entities_changed;
            if let Some(reply) = &draft.reply_to {
                match reply.as_ref() {
                    InputReplyTo::InputReplyToMessage(reply) => {
                        result.thread_id = thread.or(reply.top_msg_id).unwrap_or(0);
                        result.reply_to_message_id = if reply.reply_to_msg_id == result.thread_id {
                            0
                        } else {
                            reply.reply_to_msg_id
                        };
                        result.has_unsupported_content |= reply.reply_to_peer_id.is_some()
                            || reply.quote_text.is_some()
                            || reply.quote_entities.is_some()
                            || reply.quote_offset.is_some()
                            || reply.monoforum_peer_id.is_some()
                            || reply.todo_item_id.is_some()
                            || reply.poll_option.is_some()
                            || reply.quote_rich.is_some();
                    }
                    _ => result.has_unsupported_content = true,
                }
            }
        }
    }
    result
}

use crate::message_entities::draft_entities_json;

pub fn save_request(
    peer: InputPeer,
    draft: &CloudDraft,
    peers: &crate::HashMap<i64, crate::peers::CachedPeer>,
) -> Result<MessagesSaveDraftRequest, MtprotoError> {
    if !draft.is_text_composer_compatible() {
        return Err(MtprotoError::Message(
            "this draft contains content that cannot be changed by the text composer".into(),
        ));
    }
    draft_request(peer, draft, peers, None)
}

/// Build a draft write from editor-owned metadata and an independently prepared rich document.
pub fn save_rich_request(
    peer: InputPeer,
    draft: &CloudDraft,
    peers: &crate::HashMap<i64, crate::peers::CachedPeer>,
    document: &InputRichMessage,
) -> Result<MessagesSaveDraftRequest, MtprotoError> {
    if !draft.is_text_composer_compatible() {
        return Err(MtprotoError::Message(
            "rich draft requires editor-owned metadata".into(),
        ));
    }
    crate::messages::rich_send::validate_document(document)?;
    draft_request(peer, draft, peers, Some(Box::new(document.clone())))
}

fn draft_request(
    peer: InputPeer,
    draft: &CloudDraft,
    peers: &crate::HashMap<i64, crate::peers::CachedPeer>,
    document: Option<Box<InputRichMessage>>,
) -> Result<MessagesSaveDraftRequest, MtprotoError> {
    if draft.thread_id < 0 || draft.reply_to_message_id < 0 {
        return Err(MtprotoError::Message("invalid draft reply context".into()));
    }
    let (_, reply_to) =
        crate::messages_mapping::input_reply_to_thread(draft.reply_to_message_id, draft.thread_id);
    let (_, entities) =
        crate::message_entities::input_entities_from_json(draft.entities_json.as_deref(), peers)?;
    Ok(MessagesSaveDraftRequest {
        flags: (u32::from(draft.no_webpage) << 1)
            | (u32::from(entities.is_some()) << 3)
            | (u32::from(reply_to.is_some()) << 4)
            | document
                .as_ref()
                .map_or(0, |_| MessagesSaveDraftRequest::RICH_MESSAGE_FLAG),
        no_webpage: draft
            .no_webpage
            .then(|| Box::new(True::True(TrueConstructor {}))),
        invert_media: None,
        reply_to,
        peer: Box::new(peer),
        message: draft.text.clone(),
        entities,
        media: None,
        effect: None,
        suggested_post: None,
        rich_message: document,
    })
}

#[cfg(test)]
#[path = "../tests/unit/drafts_tests.rs"]
mod tests;
