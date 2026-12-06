use crate::access::with_interactive_client_mut;
use crate::dispatch::send_with_persisted_receipt;
use crate::session::call_with_migrate;
use crate::{MtprotoError, OutgoingMessageResult, SendOptions};
use mono_proto::codec::{Decoder, Encoder, Limits, TlDecode, TlEncode};
use mono_proto_messages::messages::rich_send;
use mono_proto_runtime::rpc::with_rpc_timeout_secs;
use mono_proto_types::peers::{input_peer_from_cached, require_usable_peer};

mod policy;

pub use mono_proto::latest::api::{InputRichMessage, RichMessage};
pub use policy::{PostingMode, RichMessagePolicy, get_policy};

/// Freeze a send payload before registering its random ID.
pub fn encode_document(document: &InputRichMessage) -> Result<Vec<u8>, MtprotoError> {
    let mut encoder = Encoder::new();
    document.encode(&mut encoder).map_err(rich_codec_error)?;
    Ok(encoder.into_bytes())
}

/// Accept an older payload only when the current schema can reproduce its
/// complete encoding. A retry must use the original document bytes.
pub fn decode_document(layer: u32, bytes: &[u8]) -> Result<InputRichMessage, MtprotoError> {
    if layer == 0 || layer > mono_proto::LATEST_API_LAYER {
        return Err(MtprotoError::Message(
            "unsupported rich message layer".into(),
        ));
    }
    let mut decoder = Decoder::new(bytes, Limits::default()).map_err(rich_codec_error)?;
    let document = InputRichMessage::decode(&mut decoder).map_err(rich_codec_error)?;
    decoder.finish().map_err(rich_codec_error)?;
    if encode_document(&document)? != bytes {
        return Err(MtprotoError::Message(
            "rich message encoding changed".into(),
        ));
    }
    Ok(document)
}

fn rich_codec_error(error: mono_proto::codec::Error) -> MtprotoError {
    MtprotoError::Message(error.to_string())
}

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

pub fn fetch_editable_document(
    handle: u64,
    chat_id: i64,
    message_id: i32,
    revision: i64,
) -> Result<Option<RichMessage>, MtprotoError> {
    with_interactive_client_mut(handle, |state| {
        with_rpc_timeout_secs(15, || {
            call_with_migrate(state, |state| {
                mono_proto_messages::dialogs::rich_rpc::fetch_editable_rich_document(
                    &mut state.snapshot,
                    state.api_id,
                    &state.peers,
                    state.user_id,
                    chat_id,
                    message_id,
                    revision,
                )
            })
        })
    })
}
