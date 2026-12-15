//! Shared InvokeWithLayer(InitConnection(...)) helpers for API RPCs.

use std::cell::RefCell;
use std::sync::LazyLock;

use mono_proto::LATEST_API_LAYER;
use mono_proto::codec::{Boxed, BoxedDecode, TlEncode};
use mono_proto::latest::api::{
    InitConnectionRequest, InvokeWithLayerRequest, InvokeWithoutUpdatesRequest, UploadFile,
    UploadGetFileRequest,
};
use mono_proto_session::Snapshot;
use parking_lot::Mutex;

use crate::InitConnectionInfo;
use crate::MtprotoError;
use crate::rpc::{self, BoxedQuery};

static INIT_CONNECTION: LazyLock<Mutex<InitConnectionInfo>> =
    LazyLock::new(|| Mutex::new(InitConnectionInfo::default()));

pub fn set_init_connection_info(info: InitConnectionInfo) {
    *INIT_CONNECTION.lock() = info.sanitized();
}

fn current_init_connection() -> InitConnectionInfo {
    INIT_CONNECTION.lock().clone()
}

pub use crate::invoke_scope::{invoking_without_updates, with_invoke_without_updates};

pub fn wrap_init_connection<X: TlEncode>(
    api_id: i32,
    query: X,
) -> InvokeWithLayerRequest<BoxedQuery<InitConnectionRequest<BoxedQuery<X>>>> {
    wrap_init_connection_at_layer(api_id, LATEST_API_LAYER as i32, query)
}

pub fn wrap_init_connection_at_layer<X: TlEncode>(
    api_id: i32,
    layer: i32,
    query: X,
) -> InvokeWithLayerRequest<BoxedQuery<InitConnectionRequest<BoxedQuery<X>>>> {
    let info = current_init_connection();
    InvokeWithLayerRequest {
        layer,
        query: BoxedQuery(InitConnectionRequest {
            flags: 0,
            api_id,
            device_model: info.device_model,
            system_version: info.system_version,
            app_version: info.app_version,
            system_lang_code: info.system_lang_code,
            lang_pack: info.lang_pack,
            lang_code: info.lang_code,
            proxy: None,
            params: None,
            query: BoxedQuery(query),
        }),
    }
}

/// File queries must not subscribe the connection for updates.
/// https://core.telegram.org/api/invoking#disabling-updates
/// https://core.telegram.org/api/files (separate sessions; default for file queries)
pub fn wrap_init_connection_without_updates<X: TlEncode + Boxed>(
    api_id: i32,
    query: X,
) -> InvokeWithLayerRequest<
    BoxedQuery<InitConnectionRequest<BoxedQuery<InvokeWithoutUpdatesRequest<BoxedQuery<X>>>>>,
> {
    wrap_init_connection(
        api_id,
        InvokeWithoutUpdatesRequest {
            query: BoxedQuery(query),
        },
    )
}

pub fn wrap_without_updates<X: TlEncode + Boxed>(
    query: X,
) -> InvokeWithoutUpdatesRequest<BoxedQuery<X>> {
    InvokeWithoutUpdatesRequest {
        query: BoxedQuery(query),
    }
}

pub fn migrate_dc(err: &MtprotoError) -> Option<i32> {
    let MtprotoError::Message(msg) = err else {
        return None;
    };
    if let Some(idx) = msg.find("MIGRATE_") {
        let rest = &msg[idx + "MIGRATE_".len()..];
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if let Ok(dc) = digits.parse::<i32>() {
            return Some(dc);
        }
    }
    None
}

pub fn invoke_api<Req, Res>(
    snapshot: &mut Snapshot,
    api_id: i32,
    request: Req,
) -> Result<Res, MtprotoError>
where
    Req: TlEncode + Boxed + Clone,
    Res: BoxedDecode,
{
    if invoking_without_updates() {
        invoke_api_without_updates(snapshot, api_id, request)
    } else {
        // The main connection receives both correlated RPC results and updates.
        invoke_api_allow_updates(snapshot, api_id, request)
    }
}

/// `updates.getDifference` / `updates.getState` / channel difference: this
/// lane is the updates subscriber. Do not wrap `invokeWithoutUpdates`.
/// https://core.telegram.org/api/invoking#disabling-updates
/// Body actually written on the updates lane, including gzip when it shrinks the query.
pub fn encode_updates_lane_body(body: &[u8]) -> Vec<u8> {
    rpc::gzip_if_smaller(body)
}

pub fn invoke_api_allow_updates<Req, Res>(
    snapshot: &mut Snapshot,
    api_id: i32,
    request: Req,
) -> Result<Res, MtprotoError>
where
    Req: TlEncode + Boxed + Clone,
    Res: BoxedDecode,
{
    let span = crate::perf::span_dyn(|| perf_op(Req::CONSTRUCTOR_ID));
    span.with(|| {
        invoke_encoded(snapshot, Req::CONSTRUCTOR_ID, |new_connection| {
            if new_connection {
                rpc::encode_boxed_bytes(&wrap_init_connection(api_id, request.clone()))
                    .map(|body| encode_updates_lane_body(&body))
            } else {
                rpc::encode_boxed_bytes(&request).map(|body| encode_updates_lane_body(&body))
            }
        })
    })
}

/// `upload.getFile` / other file RPCs: wrap `invokeWithoutUpdates` so the
/// file TCP does not receive `updates#74ae4240` while waiting for `rpc_result`.
pub fn invoke_api_without_updates<Req, Res>(
    snapshot: &mut Snapshot,
    api_id: i32,
    request: Req,
) -> Result<Res, MtprotoError>
where
    Req: TlEncode + Boxed + Clone,
    Res: BoxedDecode,
{
    let span = crate::perf::span_dyn(|| perf_op(Req::CONSTRUCTOR_ID));
    span.with(|| {
        invoke_encoded(snapshot, Req::CONSTRUCTOR_ID, |new_connection| {
            if new_connection {
                rpc::encode_boxed_bytes(&wrap_init_connection_without_updates(
                    api_id,
                    request.clone(),
                ))
            } else {
                rpc::encode_boxed_bytes(&wrap_without_updates(request.clone()))
            }
        })
    })
}

/// File RPCs sent as one batch on one session, each wrapped with `invokeWithoutUpdates`;
/// the first query on a fresh connection carries InitConnection.
pub fn invoke_api_batch_without_updates<Req, Res>(
    snapshot: &mut Snapshot,
    api_id: i32,
    requests: Vec<Req>,
) -> Result<Vec<Result<Res, MtprotoError>>, MtprotoError>
where
    Req: TlEncode + Boxed + Clone,
    Res: BoxedDecode,
{
    invoke_api_batch_without_updates_streaming(snapshot, api_id, requests, &mut |_, _| None)
}

pub fn invoke_api_batch_without_updates_streaming<Req, Res>(
    snapshot: &mut Snapshot,
    api_id: i32,
    requests: Vec<Req>,
    on_chunk: &mut dyn FnMut(usize, Result<Res, MtprotoError>) -> Option<Req>,
) -> Result<Vec<Result<Res, MtprotoError>>, MtprotoError>
where
    Req: TlEncode + Boxed + Clone,
    Res: BoxedDecode,
{
    invoke_streaming_batch(snapshot, api_id, requests, on_chunk, |_, _| {})
}

#[doc(hidden)]
pub fn invoke_get_file_batch_streaming(
    snapshot: &mut Snapshot,
    api_id: i32,
    requests: Vec<UploadGetFileRequest>,
    on_chunk: &mut dyn FnMut(
        usize,
        Result<UploadFile, MtprotoError>,
    ) -> Option<UploadGetFileRequest>,
) -> Result<Vec<Result<UploadFile, MtprotoError>>, MtprotoError> {
    invoke_streaming_batch(
        snapshot,
        api_id,
        requests,
        on_chunk,
        crate::download_metrics::observe_origin_payload,
    )
}

fn invoke_streaming_batch<Req, Res>(
    snapshot: &mut Snapshot,
    api_id: i32,
    requests: Vec<Req>,
    on_chunk: &mut dyn FnMut(usize, Result<Res, MtprotoError>) -> Option<Req>,
    observe: impl Fn(&Req, &Res),
) -> Result<Vec<Result<Res, MtprotoError>>, MtprotoError>
where
    Req: TlEncode + Boxed + Clone,
    Res: BoxedDecode,
{
    if requests.is_empty() {
        return Ok(Vec::new());
    }
    let replay_safe = replay_safe_method(Req::CONSTRUCTOR_ID);
    let _span = crate::perf::span("rpc:pipeline");
    run_streaming_batch(
        api_id,
        requests,
        on_chunk,
        observe,
        |make_bodies, complete| {
            rpc::invoke_batch_raw_with_retry_streaming(snapshot, replay_safe, make_bodies, complete)
                .map(|_| ())
        },
    )
}

/// Consume each response with its original request, refilling at most one request per completion.
/// Returning no refill drains the remaining requests. A callback error closes the connection
/// and aborts the batch.
pub fn invoke_api_batch_without_updates_consuming<Req, Res>(
    snapshot: &mut Snapshot,
    api_id: i32,
    requests: Vec<Req>,
    on_chunk: &mut dyn FnMut(Req, Result<Res, MtprotoError>) -> Result<Option<Req>, MtprotoError>,
) -> Result<(), MtprotoError>
where
    Req: TlEncode + Boxed + Clone,
    Res: BoxedDecode,
{
    if requests.is_empty() {
        return Ok(());
    }
    let replay_safe = replay_safe_method(Req::CONSTRUCTOR_ID);
    let _span = crate::perf::span("rpc:pipeline");
    let requests = RefCell::new(requests.into_iter().map(Some).collect::<Vec<_>>());
    rpc::invoke_batch_raw_consuming(
        snapshot,
        replay_safe,
        |new_connection| {
            let mut requests = requests.borrow_mut();
            requests.retain(Option::is_some);
            requests
                .iter()
                .flatten()
                .enumerate()
                .map(|(index, request)| {
                    encode_batch_request(api_id, request.clone(), new_connection && index == 0)
                })
                .collect()
        },
        &mut |index, response| {
            record_media_rpc_response(Req::CONSTRUCTOR_ID, response.as_ref().err());
            let request = requests.borrow_mut()[index]
                .take()
                .expect("active batch request");
            let response = match response {
                Ok(bytes) => decode_response::<Res>(&bytes),
                Err(err) => Err(err),
            };
            let Some(refill) = on_chunk(request, response)? else {
                return Ok(None);
            };
            let body = encode_batch_request(api_id, refill.clone(), false)?;
            requests.borrow_mut()[index] = Some(refill);
            Ok(Some(body))
        },
    )
}

fn encode_batch_request<Req: TlEncode + Boxed>(
    api_id: i32,
    request: Req,
    init_connection: bool,
) -> Result<Vec<u8>, MtprotoError> {
    if init_connection {
        rpc::encode_boxed_bytes(&wrap_init_connection_without_updates(api_id, request))
    } else {
        rpc::encode_boxed_bytes(&wrap_without_updates(request))
    }
}

fn run_streaming_batch<Req, Res>(
    api_id: i32,
    requests: Vec<Req>,
    on_chunk: &mut dyn FnMut(usize, Result<Res, MtprotoError>) -> Option<Req>,
    observe: impl Fn(&Req, &Res),
    run: impl FnOnce(
        &mut dyn FnMut(bool) -> Result<Vec<Vec<u8>>, MtprotoError>,
        &mut dyn FnMut(usize, Result<&[u8], &MtprotoError>) -> Option<Vec<u8>>,
    ) -> Result<(), MtprotoError>,
) -> Result<Vec<Result<Res, MtprotoError>>, MtprotoError>
where
    Req: TlEncode + Boxed + Clone,
    Res: BoxedDecode,
{
    let requests = RefCell::new(requests.into_iter().map(Some).collect::<Vec<_>>());
    // Attempt-local indices restart after reconnect; the producer sees stable logical indices.
    let attempt_indices = RefCell::new(Vec::new());
    let mut results = Vec::new();
    let mut refill_error = None;
    let raw = run(
        &mut |new_connection| {
            let requests = requests.borrow();
            let mut indices = attempt_indices.borrow_mut();
            indices.clear();
            let mut bodies = Vec::new();
            for (index, request) in requests.iter().enumerate() {
                let Some(request) = request else { continue };
                let init_connection = new_connection && bodies.is_empty();
                bodies.push(encode_batch_request(
                    api_id,
                    request.clone(),
                    init_connection,
                )?);
                indices.push(index);
            }
            Ok(bodies)
        },
        &mut |index, raw_res| {
            let mut indices = attempt_indices.borrow_mut();
            let logical_index = indices[index];
            let mut requests = requests.borrow_mut();
            let request = requests[logical_index].take()?;
            record_media_rpc_response(Req::CONSTRUCTOR_ID, raw_res.err());
            results.resize_with(requests.len(), || None);
            let decode = || match raw_res {
                Ok(bytes) => decode_response::<Res>(bytes),
                Err(err) => Err((*err).clone()),
            };
            let result = decode();
            if let Ok(response) = &result {
                observe(&request, response);
            }
            results[logical_index] = Some(result);
            if refill_error.is_some() {
                return None;
            }
            let refill = on_chunk(logical_index, decode())?;
            match encode_batch_request(api_id, refill.clone(), false) {
                Ok(body) => {
                    indices.push(requests.len());
                    requests.push(Some(refill));
                    Some(body)
                }
                Err(error) => {
                    refill_error = Some(error);
                    None
                }
            }
        },
    );
    if let Some(error) = refill_error {
        return Err(error);
    }
    raw?;
    results.resize_with(requests.into_inner().len(), || None);
    results
        .into_iter()
        .map(|entry| entry.ok_or_else(|| MtprotoError::Message("missing rpc result".into())))
        .collect()
}

/// Short method label for perf spans. Unknown ids stay as hex so no method is
/// silently mislabelled.
fn perf_op(id: u32) -> String {
    use mono_proto::latest::api::*;
    let name = match id {
        HelpGetConfigRequest::ID => "getConfig",
        MessagesGetDialogsRequest::ID => "getDialogs",
        MessagesGetPinnedDialogsRequest::ID => "getPinnedDialogs",
        MessagesGetWebPagePreviewRequest::ID => "getWebPagePreview",
        MessagesGetDialogFiltersRequest::ID => "getDialogFilters",
        MessagesGetHistoryRequest::ID => "getHistory",
        MessagesGetRichMessageRequest::ID => "getRichMessage",
        MessagesGetMessagesRequest::ID => "getMessages",
        MessagesGetRepliesRequest::ID => "getReplies",
        MessagesGetForumTopicsRequest::ID => "getForumTopics",
        UploadGetFileRequest::ID => "getFile",
        UsersGetFullUserRequest::ID => "getFullUser",
        ChannelsGetFullChannelRequest::ID => "getFullChannel",
        UpdatesGetDifferenceRequest::ID => "getDifference",
        UpdatesGetChannelDifferenceRequest::ID => "getChannelDifference",
        UpdatesGetStateRequest::ID => "getState",
        MessagesSendMessageRequest::ID => "sendMessage",
        MessagesSendMediaRequest::ID => "sendMedia",
        _ => return format!("rpc:{id:#010x}"),
    };
    format!("rpc:{name}")
}

/// Only read methods can be replayed after an uncertain transport failure.
/// Mutations need application-level correlation; unknown methods default to no replay.
fn replay_safe_method(id: u32) -> bool {
    use mono_proto::latest::api::*;
    matches!(
        id,
        HelpGetConfigRequest::ID
            | HelpGetAppConfigRequest::ID
            | AccountGetPasswordRequest::ID
            | AccountGetAuthorizationsRequest::ID
            | MessagesGetDialogsRequest::ID
            | MessagesGetPinnedDialogsRequest::ID
            | MessagesGetWebPagePreviewRequest::ID
            | MessagesGetDialogFiltersRequest::ID
            | MessagesGetHistoryRequest::ID
            | MessagesGetMessagesRequest::ID
            | MessagesGetScheduledHistoryRequest::ID
            | MessagesGetScheduledMessagesRequest::ID
            | MessagesGetRepliesRequest::ID
            | MessagesGetForumTopicsRequest::ID
            | MessagesGetForumTopicsByIdRequest::ID
            | ChannelsGetMessagesRequest::ID
            | UpdatesGetDifferenceRequest::ID
            | UpdatesGetChannelDifferenceRequest::ID
            | UpdatesGetStateRequest::ID
            | UploadGetFileRequest::ID
            | UploadSaveFilePartRequest::ID
            | UploadSaveBigFilePartRequest::ID
            | UsersGetFullUserRequest::ID
            | ChannelsGetFullChannelRequest::ID
            | ChannelsGetParticipantsRequest::ID
            | MessagesGetFullChatRequest::ID
            | MessagesGetDiscussionMessageRequest::ID
            | MessagesGetRecentReactionsRequest::ID
            | MessagesGetTopReactionsRequest::ID
            | MessagesGetSavedGifsRequest::ID
            | MessagesGetCustomEmojiDocumentsRequest::ID
            | MessagesGetStickerSetRequest::ID
            | MessagesSearchRequest::ID
            | MessagesGetWebPageRequest::ID
            | UploadGetWebFileRequest::ID
    )
}

// Only call at raw RPC completion sites. Local transfer cooldowns can synthesize the same error text.
pub(crate) fn record_media_rpc_response(id: u32, error: Option<&MtprotoError>) {
    if crate::perf::enabled()
        && let Some(counter) = media_rpc_response_counter(id, error)
    {
        crate::perf::count(counter);
    }
}

pub(crate) fn is_media_part_rpc(id: u32) -> bool {
    use mono_proto::latest::api::*;
    matches!(
        id,
        UploadGetFileRequest::ID
            | UploadGetCdnFileRequest::ID
            | UploadReuploadCdnFileRequest::ID
            | UploadSaveFilePartRequest::ID
            | UploadSaveBigFilePartRequest::ID
    )
}

fn media_rpc_response_counter(id: u32, error: Option<&MtprotoError>) -> Option<&'static str> {
    if !is_media_part_rpc(id) {
        return None;
    }
    let flood = match error {
        None => false,
        Some(MtprotoError::Message(message)) => {
            let (code, reason) = message.strip_prefix("RPC ")?.split_once(": ")?;
            code.parse::<i32>().ok()? == 420
                && reason
                    .strip_prefix("FLOOD_WAIT_")
                    .or_else(|| reason.strip_prefix("FLOOD_PREMIUM_WAIT_"))
                    .is_some_and(|seconds| {
                        seconds.bytes().all(|byte| byte.is_ascii_digit())
                            && seconds.parse::<u32>().is_ok()
                    })
        }
        Some(_) => return None,
    };
    // One counter per response keeps the availability signal in the same snapshot as the event.
    Some(if flood {
        "media.rpc.flood_wait"
    } else {
        "media.rpc.other_response"
    })
}

fn invoke_encoded<Res>(
    snapshot: &mut Snapshot,
    id: u32,
    encode: impl FnMut(bool) -> Result<Vec<u8>, MtprotoError>,
) -> Result<Res, MtprotoError>
where
    Res: BoxedDecode,
{
    let media_rpc = (crate::perf::enabled() && is_media_part_rpc(id)).then_some(id);
    let response =
        rpc::invoke_api_raw_with_retry_factory(snapshot, replay_safe_method(id), encode, media_rpc);
    match response {
        Ok(body) => decode_response(&body),
        Err(err) => {
            if let Some(dc) = migrate_dc(&err) {
                rpc::drop_live_transport();
                let MtprotoError::Message(message) = &err else {
                    return Err(err);
                };
                // Keep FILE_MIGRATE distinguishable: media moves only its
                // file lane, while USER/NETWORK_MIGRATE may transfer the
                // account authorization to a new home DC.
                let prefix = if message.contains("FILE_MIGRATE") {
                    "FILE_MIGRATE"
                } else {
                    "MIGRATE"
                };
                return Err(MtprotoError::Message(format!("{prefix}_{dc}")));
            }
            Err(err)
        }
    }
}

fn decode_response<Res: BoxedDecode>(body: &[u8]) -> Result<Res, MtprotoError> {
    let mut decoder = mono_proto::codec::Decoder::new(body, mono_proto::codec::Limits::default())
        .map_err(|e| MtprotoError::Message(e.to_string()))?;
    let response =
        Res::decode_boxed(&mut decoder).map_err(|e| MtprotoError::Message(e.to_string()))?;
    decoder
        .finish()
        .map_err(|e| MtprotoError::Message(e.to_string()))?;
    Ok(response)
}

#[cfg(test)]
#[path = "../tests/unit/api_invoke_tests.rs"]
mod tests;
