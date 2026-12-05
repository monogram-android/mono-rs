#[cfg(test)]
#[path = "../tests/unit/drafts_tests.rs"]
mod tests;

use crate::{access::with_client_mut, session::call_with_migrate};
use mono_proto::latest::api::*;
use mono_proto_types::MtprotoError;
use mono_proto_types::peers::{input_peer_from_cached, require_usable_peer};

pub use mono_proto_types::event_types::{CloudDraft, CloudRichDraft};

pub fn get_cloud_drafts(handle: u64) -> Result<Vec<CloudDraft>, MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            let response: Updates = mono_proto_runtime::api_invoke::invoke_api(
                &mut state.snapshot,
                state.api_id,
                MessagesGetAllDraftsRequest {},
            )?;
            crate::management::cache_response_peers(state, &response);
            Ok(drafts_from_updates(&response))
        })
    })
}

pub fn save_cloud_draft(handle: u64, draft: CloudDraft) -> Result<(), MtprotoError> {
    if !draft.is_text_composer_compatible() {
        return Err(MtprotoError::Message(
            "this draft contains content that cannot be changed by the text composer".into(),
        ));
    }
    if draft.thread_id < 0 || draft.reply_to_message_id < 0 {
        return Err(MtprotoError::Message("invalid draft reply context".into()));
    }
    save_draft(handle, &draft, None)
}

pub fn save_rich_cloud_draft(
    handle: u64,
    draft: &CloudDraft,
    document: &InputRichMessage,
) -> Result<(), MtprotoError> {
    save_draft(handle, draft, Some(document))
}

fn save_draft(
    handle: u64,
    draft: &CloudDraft,
    document: Option<&InputRichMessage>,
) -> Result<(), MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            let peer = input_peer_from_cached(require_usable_peer(&state.peers, draft.chat_id)?);
            let request = match document {
                Some(document) => mono_proto_messages::drafts::save_rich_request(
                    peer,
                    draft,
                    &state.peers,
                    document,
                ),
                None => save_request(peer, draft, &state.peers),
            }?;
            let response: Bool = mono_proto_runtime::api_invoke::invoke_api(
                &mut state.snapshot,
                state.api_id,
                request,
            )?;
            match response {
                Bool::BoolTrue(_) => Ok(()),
                Bool::BoolFalse(_) => Err(MtprotoError::Message("draft was not saved".into())),
            }
        })
    })
}

pub fn clear_cloud_draft(handle: u64, chat_id: i64, thread_id: i32) -> Result<(), MtprotoError> {
    if thread_id < 0 {
        return Err(MtprotoError::Message("invalid draft reply context".into()));
    }
    save_cloud_draft(handle, empty_cloud_draft(chat_id, thread_id))
}

pub use mono_proto_messages::drafts::{
    draft_from_update, drafts_from_updates, empty_cloud_draft, save_request,
};
