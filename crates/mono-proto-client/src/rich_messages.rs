use crate::access::with_interactive_client_mut;
use crate::dispatch::send_with_persisted_receipt;
use crate::session::call_with_migrate;
use crate::{MtprotoError, OutgoingMessageResult, SendOptions};
use mono_proto_messages::messages::rich_send;
use mono_proto_runtime::rpc::with_rpc_timeout_secs;
use mono_proto_types::peers::{input_peer_from_cached, require_usable_peer};

mod policy;

pub use mono_proto::latest::api::InputRichMessage;
pub use policy::{PostingMode, RichMessagePolicy, get_policy};

pub fn send(
    handle: u64,
    chat_id: i64,
    reply_to: i32,
    thread_id: i32,
    random_id: i64,
    document: &InputRichMessage,
    options: &SendOptions,
) -> Result<OutgoingMessageResult, MtprotoError> {
    send_with_persisted_receipt(handle, random_id, |state| {
        rich_send::send_rich(
            &mut state.snapshot,
            state.api_id,
            &state.peers,
            &mut state.media,
            chat_id,
            reply_to,
            thread_id,
            random_id,
            document,
            options,
        )
    })
}

pub fn edit(
    handle: u64,
    chat_id: i64,
    message_id: i32,
    document: &InputRichMessage,
) -> Result<(), MtprotoError> {
    with_interactive_client_mut(handle, |state| {
        with_rpc_timeout_secs(15, || {
            call_with_migrate(state, |state| {
                let peer = input_peer_from_cached(require_usable_peer(&state.peers, chat_id)?);
                rich_send::edit_rich(
                    &mut state.snapshot,
                    state.api_id,
                    peer,
                    message_id,
                    document,
                )
            })
        })
    })
}
