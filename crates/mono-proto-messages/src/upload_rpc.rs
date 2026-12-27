//! File upload parts and outgoing media.
//! https://core.telegram.org/api/files
//! https://core.telegram.org/method/upload.saveFilePart
//! https://core.telegram.org/method/upload.saveBigFilePart
//! https://core.telegram.org/method/messages.sendMedia
//! https://core.telegram.org/method/messages.sendMultiMedia

use crate::HashMap;
use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::time::Duration;

use mono_proto::latest::api::{
    Bool, Document, DocumentAttribute, DocumentAttributeAudioConstructor,
    DocumentAttributeFilenameConstructor, DocumentAttributeVideoConstructor, InputDocument,
    InputDocumentConstructor, InputFile, InputFileBigConstructor, InputFileConstructor, InputMedia,
    InputMediaDocumentConstructor, InputMediaPhotoConstructor,
    InputMediaUploadedDocumentConstructor, InputMediaUploadedPhotoConstructor, InputPhoto,
    InputPhotoConstructor, InputSingleMedia, InputSingleMediaConstructor, MessageMedia,
    MessagesEditMessageRequest, MessagesSendMediaRequest, MessagesSendMultiMediaRequest,
    MessagesUploadMediaRequest, Photo, True, TrueConstructor, Updates,
    UploadSaveBigFilePartRequest, UploadSaveFilePartRequest, Vector, VectorConstructor,
};
use mono_proto_session::Snapshot;

use crate::api_invoke;
use crate::media::MediaIndex;
use crate::message_entities::input_entities_from_json;
use crate::messages_mapping::{input_reply_to_thread, random_id};
use crate::messages_send_result::{album_send_results, implicit_ack, send_result};
use crate::peers::{self, CachedPeer, input_peer_from_cached};
use crate::{MessageDto, MtprotoError, UploadItemDto};

pub use crate::upload_limits::{FILE_PART, FILE_PART_FAST, FILE_PART_SMALL, PHOTO_MAX};

pub fn file_part() -> usize {
    crate::transfer_policy::current().file_part()
}

pub const BIG_FILE_THRESHOLD: u64 = 10 * 1024 * 1024;
pub const ALBUM_MAX: usize = 10;
pub const MAX_PARTS_IN_FLIGHT: usize = 8;

/// Round trip at or above this sends one 32 KiB part.
/// https://core.telegram.org/api/files
pub const SLOW_UPLOAD_RTT: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UploadLimits {
    pub part_size: usize,
    pub in_flight: usize,
}

/// Honor the configured part size with at most eight parts in flight. A tiny
/// file or slow link uses one 32 KiB part at a time.
/// https://core.telegram.org/api/files
pub fn upload_limits(size: u64, rtt: Option<Duration>) -> UploadLimits {
    let slow = rtt.is_some_and(|rtt| rtt >= SLOW_UPLOAD_RTT);
    if slow || size <= FILE_PART_SMALL as u64 {
        UploadLimits {
            part_size: FILE_PART_SMALL,
            in_flight: 1,
        }
    } else {
        UploadLimits {
            part_size: file_part(),
            in_flight: MAX_PARTS_IN_FLIGHT,
        }
    }
}

pub fn is_big_file(size: u64) -> bool {
    size > BIG_FILE_THRESHOLD
}

pub fn part_count(size: u64) -> i32 {
    part_count_for(size, upload_limits(size, None).part_size)
}

fn part_count_for(size: u64, part_size: usize) -> i32 {
    if size == 0 || part_size == 0 {
        0
    } else {
        size.div_ceil(part_size as u64) as i32
    }
}

pub fn album_group(kind: &str) -> Option<&'static str> {
    match kind {
        "photo" | "video" => Some("media"),
        "document" => Some("document"),
        _ => None,
    }
}

/// Mixed photo/video + document albums are invalid (`MEDIA_GROUPED_INVALID`).
/// More than 10 items is `MULTI_MEDIA_TOO_LONG`.
pub fn validate_album(kinds: &[&str]) -> Result<(), MtprotoError> {
    if kinds.is_empty() {
        return Err(MtprotoError::Message("empty album".into()));
    }
    if kinds.len() > ALBUM_MAX {
        return Err(MtprotoError::Message("MULTI_MEDIA_TOO_LONG".into()));
    }
    let mut group: Option<&str> = None;
    for kind in kinds {
        let next = album_group(kind)
            .ok_or_else(|| MtprotoError::Message("MEDIA_GROUPED_INVALID".into()))?;
        match group {
            None => group = Some(next),
            Some(existing) if existing != next => {
                return Err(MtprotoError::Message("MEDIA_GROUPED_INVALID".into()));
            }
            Some(_) => {}
        }
    }
    Ok(())
}

pub fn send_uploaded(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &HashMap<i64, CachedPeer>,
    media_index: &mut MediaIndex,
    chat_id: i64,
    item: &UploadItemDto,
    input: InputFile,
    reply_to_msg_id: i32,
    top_msg_id: i32,
    entities_json: Option<&str>,
) -> Result<MessageDto, MtprotoError> {
    let mut normalized = item.clone();
    if normalized.random_id == 0 {
        normalized.random_id = random_id();
    }
    match send_uploaded_with_options(
        snapshot,
        api_id,
        peers,
        media_index,
        chat_id,
        &normalized,
        input,
        reply_to_msg_id,
        top_msg_id,
        entities_json,
        &crate::SendOptions::default(),
    )? {
        crate::OutgoingMessageResult::Sent { message } => Ok(message),
        crate::OutgoingMessageResult::Scheduled { .. } => Err(MtprotoError::Message(
            "unexpected scheduled upload result".into(),
        )),
    }
}

pub fn send_uploaded_with_options(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &HashMap<i64, CachedPeer>,
    media_index: &mut MediaIndex,
    chat_id: i64,
    item: &UploadItemDto,
    input: InputFile,
    reply_to_msg_id: i32,
    top_msg_id: i32,
    entities_json: Option<&str>,
    options: &crate::SendOptions,
) -> Result<crate::OutgoingMessageResult, MtprotoError> {
    send_uploaded_with_waveform(
        snapshot,
        api_id,
        peers,
        media_index,
        chat_id,
        item,
        input,
        reply_to_msg_id,
        top_msg_id,
        entities_json,
        options,
        None,
    )
}

pub fn send_uploaded_with_waveform(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &HashMap<i64, CachedPeer>,
    media_index: &mut MediaIndex,
    chat_id: i64,
    item: &UploadItemDto,
    input: InputFile,
    reply_to_msg_id: i32,
    top_msg_id: i32,
    entities_json: Option<&str>,
    options: &crate::SendOptions,
    voice_waveform: Option<&[u8]>,
) -> Result<crate::OutgoingMessageResult, MtprotoError> {
    options.validate(item.random_id)?;
    if item.random_id == 0 {
        return Err(MtprotoError::Message(
            "upload options require a persisted random id".into(),
        ));
    }
    // The waveform path bypasses input_media, so reject voice spoiler/ttl here too.
    if item.kind == "voice" && (item.spoiler || item.ttl_seconds.is_some()) {
        return Err(MtprotoError::Message(
            "spoiler and ttl are not supported for voice".into(),
        ));
    }
    let cached = peers::require_usable_peer(peers, chat_id)?;
    let media = match voice_waveform {
        Some(waveform)
            if item.kind == "voice"
                && !waveform.is_empty()
                && waveform.len() <= (VOICE_WAVEFORM_SAMPLES * 5).div_ceil(8) =>
        {
            uploaded_document(item, input, false, Some(waveform))
        }
        Some(_) => return Err(MtprotoError::Message("invalid voice waveform".into())),
        None => input_media(item, input)?,
    };
    let random = if item.random_id != 0 {
        item.random_id
    } else {
        random_id()
    };
    let (reply_flag, reply_to) = input_reply_to_thread(reply_to_msg_id, top_msg_id);
    let (_, entities) = input_entities_from_json(entities_json, peers)?;
    let entities_flag = if entities.is_some() {
        MessagesSendMediaRequest::ENTITIES_FLAG
    } else {
        0
    };
    let mut request = MessagesSendMediaRequest {
        flags: reply_flag | entities_flag,
        silent: None,
        background: None,
        clear_draft: None,
        noforwards: None,
        update_stickersets_order: None,
        invert_media: None,
        allow_paid_floodskip: None,
        peer: Box::new(input_peer_from_cached(cached)),
        reply_to,
        media: Box::new(media),
        message: item.caption.clone(),
        random_id: random,
        reply_markup: None,
        entities,
        schedule_date: None,
        schedule_repeat_period: None,
        send_as: None,
        quick_reply_shortcut: None,
        effect: None,
        allow_paid_stars: None,
        suggested_post: None,
    };
    options.apply_media(&mut request);
    let updates: Updates = api_invoke::invoke_api(snapshot, api_id, request)?;
    let mapped = send_result(
        updates.clone(),
        chat_id,
        &item.caption,
        random,
        peers,
        media_index,
    );
    if let Ok(ref result) = mapped
        && let Some(ack) = implicit_ack(&updates, result, random)
    {
        crate::rpc::enqueue_response(snapshot.dc_id, &ack)?;
    }
    crate::rpc::enqueue_response(snapshot.dc_id, &updates)?;
    let mut result = mapped?;
    let dto = match &mut result {
        crate::OutgoingMessageResult::Sent { message } => message,
        crate::OutgoingMessageResult::Scheduled { message } => &mut message.message,
    };
    if dto.entities_json.is_none() {
        dto.entities_json = entities_json.map(str::to_owned);
    }
    Ok(result)
}

fn album_entry(
    item: &UploadItemDto,
    media: InputMedia,
    peers: &HashMap<i64, CachedPeer>,
) -> Result<InputSingleMedia, MtprotoError> {
    let random = if item.random_id != 0 {
        item.random_id
    } else {
        random_id()
    };
    let (_, entities) = input_entities_from_json(item.entities_json.as_deref(), peers)?;
    Ok(InputSingleMedia::InputSingleMedia(
        InputSingleMediaConstructor {
            flags: if entities.is_some() {
                InputSingleMediaConstructor::ENTITIES_FLAG
            } else {
                0
            },
            media: Box::new(media),
            random_id: random,
            message: item.caption.clone(),
            entities,
        },
    ))
}

pub fn send_album(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &HashMap<i64, CachedPeer>,
    media_index: &mut MediaIndex,
    chat_id: i64,
    items: &[UploadItemDto],
    inputs: &[InputFile],
    reply_to_msg_id: i32,
    top_msg_id: i32,
) -> Result<Vec<MessageDto>, MtprotoError> {
    let items: Vec<_> = items
        .iter()
        .cloned()
        .map(|mut item| {
            if item.random_id == 0 {
                item.random_id = random_id();
            }
            item
        })
        .collect();
    send_album_with_options(
        snapshot,
        api_id,
        peers,
        media_index,
        chat_id,
        &items,
        inputs,
        reply_to_msg_id,
        top_msg_id,
        &crate::SendOptions::default(),
    )?
    .into_iter()
    .map(|result| match result {
        crate::OutgoingMessageResult::Sent { message } => Ok(message),
        crate::OutgoingMessageResult::Scheduled { .. } => Err(MtprotoError::Message(
            "unexpected scheduled album result".into(),
        )),
    })
    .collect()
}

pub fn send_album_with_options(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &HashMap<i64, CachedPeer>,
    media_index: &mut MediaIndex,
    chat_id: i64,
    items: &[UploadItemDto],
    inputs: &[InputFile],
    reply_to_msg_id: i32,
    top_msg_id: i32,
    options: &crate::SendOptions,
) -> Result<Vec<crate::OutgoingMessageResult>, MtprotoError> {
    let ids = items
        .iter()
        .map(|item| item.random_id)
        .collect::<std::collections::HashSet<_>>();
    if ids.contains(&0) || ids.len() != items.len() {
        return Err(MtprotoError::Message(
            "album options require distinct persisted random ids".into(),
        ));
    }
    for item in items {
        options.validate(item.random_id)?;
        input_entities_from_json(item.entities_json.as_deref(), peers)?;
    }
    let kinds: Vec<&str> = items.iter().map(|item| item.kind.as_str()).collect();
    validate_album(&kinds)?;
    if inputs.len() != items.len() {
        return Err(MtprotoError::Message("upload parts missing".into()));
    }
    let cached = peers::require_usable_peer(peers, chat_id)?;
    let mut multi = Vec::with_capacity(items.len());
    for (item, input) in items.iter().zip(inputs) {
        let uploaded = input_media(item, input.clone())?;
        let media = commit_album_media(
            snapshot,
            api_id,
            cached,
            uploaded,
            item.spoiler,
            item.ttl_seconds,
        )?;
        multi.push(Box::new(album_entry(item, media, peers)?));
    }
    let (reply_flag, reply_to) = input_reply_to_thread(reply_to_msg_id, top_msg_id);
    let identities: Vec<_> = multi
        .iter()
        .zip(items)
        .map(|(entry, item)| {
            let InputSingleMedia::InputSingleMedia(value) = entry.as_ref();
            (value.random_id, item.caption.as_str())
        })
        .collect();
    let mut request = MessagesSendMultiMediaRequest {
        flags: reply_flag,
        silent: None,
        background: None,
        clear_draft: None,
        noforwards: None,
        update_stickersets_order: None,
        invert_media: None,
        allow_paid_floodskip: None,
        peer: Box::new(input_peer_from_cached(cached)),
        reply_to,
        multi_media: Box::new(Vector::Vector(VectorConstructor {
            field_0: multi.len() as u32,
            field_1: multi,
        })),
        schedule_date: None,
        send_as: None,
        quick_reply_shortcut: None,
        effect: None,
        allow_paid_stars: None,
    };
    options.apply_album(&mut request);
    let updates: Updates = api_invoke::invoke_api(snapshot, api_id, request)?;
    let mapped = album_send_results(updates.clone(), chat_id, &identities, peers, media_index);
    if let Ok(ref results) = mapped {
        for ((random_id, _), result) in identities.iter().zip(results) {
            if let Some(ack) = implicit_ack(&updates, result, *random_id) {
                crate::rpc::enqueue_response(snapshot.dc_id, &ack)?;
            }
        }
    }
    crate::rpc::enqueue_response(snapshot.dc_id, &updates)?;
    mapped
}

pub struct UploadBatch {
    pub file_id: i64,
    pub parts_total: i32,
    pub big: bool,
    pub offset: i32,
    pub bytes: Vec<Vec<u8>>,
}

pub struct UploadStaging {
    file: File,
    file_id: i64,
    big: bool,
    parts_total: i32,
    next: i32,
    part_size: usize,
    in_flight: usize,
    size: u64,
}

pub fn open_staging(item: &UploadItemDto) -> Result<UploadStaging, MtprotoError> {
    open_staging_with_rtt(item, None)
}

pub fn open_staging_with_rtt(
    item: &UploadItemDto,
    rtt: Option<Duration>,
) -> Result<UploadStaging, MtprotoError> {
    // Reject before uploading parts the send would refuse anyway.
    validate_ttl_seconds(item.ttl_seconds)?;
    if item.kind == "voice" && (item.spoiler || item.ttl_seconds.is_some()) {
        return Err(MtprotoError::Message(
            "spoiler and ttl are not supported for voice".into(),
        ));
    }
    let path = Path::new(&item.path);
    let size = std::fs::metadata(path)
        .map_err(|e| MtprotoError::Message(e.to_string()))?
        .len();
    if size == 0 {
        return Err(MtprotoError::Message("empty file".into()));
    }
    if item.kind == "photo" && size > PHOTO_MAX {
        return Err(MtprotoError::Message("photo too large".into()));
    }
    let mut limits = upload_limits(size, rtt);
    let max_parts = crate::transfer_policy::current().upload_max_parts();
    // Slow-network chunks must still fit the account's server part-count limit.
    if part_count_for(size, limits.part_size) > max_parts {
        limits.part_size = FILE_PART_FAST;
    }
    let parts_total = part_count_for(size, limits.part_size);
    if parts_total <= 0 || parts_total > max_parts {
        return Err(MtprotoError::Message("file too large".into()));
    }
    Ok(UploadStaging {
        file: File::open(path).map_err(|e| MtprotoError::Message(e.to_string()))?,
        file_id: random_id(),
        big: is_big_file(size),
        parts_total,
        next: 0,
        part_size: limits.part_size,
        in_flight: limits.in_flight,
        size,
    })
}

impl UploadStaging {
    pub fn has_large_part(&self) -> bool {
        self.part_size > 32 * 1024 && self.size > 32 * 1024
    }

    pub fn is_complete(&self) -> bool {
        self.next >= self.parts_total
    }

    pub fn in_flight(&self) -> usize {
        self.in_flight.max(1)
    }

    pub fn limit_in_flight(&mut self, limit: usize) {
        self.in_flight = self.in_flight().min(limit.max(1));
    }

    pub fn next_batch(&mut self, width: usize) -> Option<Result<UploadBatch, MtprotoError>> {
        if self.is_complete() {
            return None;
        }
        let end = (self.next + width.max(1) as i32).min(self.parts_total);
        let mut bytes = Vec::with_capacity((end - self.next) as usize);
        for _ in self.next..end {
            match read_part(&mut self.file, self.part_size) {
                Ok(part) => bytes.push(part),
                Err(err) => return Some(Err(err)),
            }
        }
        let batch = UploadBatch {
            file_id: self.file_id,
            parts_total: self.parts_total,
            big: self.big,
            offset: self.next,
            bytes,
        };
        self.next = end;
        Some(Ok(batch))
    }
}

pub trait UploadProgress {
    fn refresh_due(&self) -> bool;
    fn report(&mut self, snapshot: &mut Snapshot, offset: i32, parts_total: i32);
}

pub fn save_streaming(
    snapshot: &mut Snapshot,
    api_id: i32,
    staging: &mut UploadStaging,
    check_owner: impl FnMut() -> Result<(), MtprotoError>,
) -> Result<(), MtprotoError> {
    save_streaming_with_progress(snapshot, api_id, staging, check_owner, None)
}

pub fn save_streaming_with_progress(
    snapshot: &mut Snapshot,
    api_id: i32,
    staging: &mut UploadStaging,
    mut check_owner: impl FnMut() -> Result<(), MtprotoError>,
    progress: Option<&mut dyn UploadProgress>,
) -> Result<(), MtprotoError> {
    let check = || {
        check_owner()?;
        crate::request_control::check()
            .map_err(|_| MtprotoError::Message("request cancelled".into()))
    };
    save_streaming_windows(
        snapshot,
        staging,
        check,
        progress,
        |snapshot, staging, initial, check, refill| {
            let file_id = initial.file_id;
            if initial.big {
                let parts_total = initial.parts_total;
                save_streaming_parts(
                    snapshot,
                    api_id,
                    staging,
                    initial,
                    check,
                    refill,
                    |file_part, bytes| UploadSaveBigFilePartRequest {
                        file_id,
                        file_part,
                        file_total_parts: parts_total,
                        bytes,
                    },
                )
            } else {
                save_streaming_parts(
                    snapshot,
                    api_id,
                    staging,
                    initial,
                    check,
                    refill,
                    |file_part, bytes| UploadSaveFilePartRequest {
                        file_id,
                        file_part,
                        bytes,
                    },
                )
            }
        },
    )
}

fn save_streaming_windows(
    snapshot: &mut Snapshot,
    staging: &mut UploadStaging,
    mut check: impl FnMut() -> Result<(), MtprotoError>,
    mut progress: Option<&mut dyn UploadProgress>,
    mut save_window: impl FnMut(
        &mut Snapshot,
        &mut UploadStaging,
        UploadBatch,
        &mut dyn FnMut() -> Result<(), MtprotoError>,
        &dyn Fn() -> bool,
    ) -> Result<(), MtprotoError>,
) -> Result<(), MtprotoError> {
    check()?;
    while let Some(initial) = staging.next_batch(staging.in_flight()) {
        let initial = initial?;
        if let Some(progress) = progress.as_deref_mut() {
            progress.report(snapshot, initial.offset, initial.parts_total);
            check()?;
        }
        // The upload receive loop owns the socket until every outstanding reply is consumed.
        // Once a refresh is due, stop refilling and report at the next drained boundary.
        save_window(snapshot, staging, initial, &mut check, &|| {
            !progress.as_deref().is_some_and(UploadProgress::refresh_due)
        })?;
        if !staging.is_complete() {
            check()?;
        }
    }
    Ok(())
}

fn save_streaming_parts<Req>(
    snapshot: &mut Snapshot,
    api_id: i32,
    staging: &mut UploadStaging,
    initial: UploadBatch,
    mut check: impl FnMut() -> Result<(), MtprotoError>,
    refill: impl Fn() -> bool,
    make: impl Fn(i32, Vec<u8>) -> Req,
) -> Result<(), MtprotoError>
where
    Req: mono_proto::codec::TlEncode + mono_proto::codec::Boxed + Clone,
{
    let requests = (initial.offset..)
        .zip(initial.bytes)
        .map(|(index, bytes)| make(index, bytes))
        .collect();
    api_invoke::invoke_api_batch_without_updates_consuming::<_, Bool>(
        snapshot,
        api_id,
        requests,
        &mut |_, response| {
            Ok(
                refill_upload_part(staging, &mut check, &refill, response)?
                    .map(|(index, bytes)| make(index, bytes)),
            )
        },
    )
}

fn refill_upload_part(
    staging: &mut UploadStaging,
    check: impl FnOnce() -> Result<(), MtprotoError>,
    refill: impl FnOnce() -> bool,
    response: Result<Bool, MtprotoError>,
) -> Result<Option<(i32, Vec<u8>)>, MtprotoError> {
    if !matches!(response?, Bool::BoolTrue(_)) {
        return Err(MtprotoError::Message("upload part rejected".into()));
    }
    check()?;
    if !refill() {
        return Ok(None);
    }
    Ok(staging.next_batch(1).transpose()?.map(|part| {
        (
            part.offset,
            part.bytes.into_iter().next().expect("one staged part"),
        )
    }))
}

pub fn save_batch(
    snapshot: &mut Snapshot,
    api_id: i32,
    batch: &UploadBatch,
) -> Result<(), MtprotoError> {
    crate::request_control::check()
        .map_err(|_| MtprotoError::Message("request cancelled".into()))?;
    let accepted = if batch.big {
        let requests: Vec<UploadSaveBigFilePartRequest> = batch
            .bytes
            .iter()
            .enumerate()
            .map(|(index, bytes)| UploadSaveBigFilePartRequest {
                file_id: batch.file_id,
                file_part: batch.offset + index as i32,
                file_total_parts: batch.parts_total,
                bytes: bytes.clone(),
            })
            .collect();
        api_invoke::invoke_api_batch_without_updates::<_, Bool>(snapshot, api_id, requests)?
    } else {
        let requests: Vec<UploadSaveFilePartRequest> = batch
            .bytes
            .iter()
            .enumerate()
            .map(|(index, bytes)| UploadSaveFilePartRequest {
                file_id: batch.file_id,
                file_part: batch.offset + index as i32,
                bytes: bytes.clone(),
            })
            .collect();
        api_invoke::invoke_api_batch_without_updates::<_, Bool>(snapshot, api_id, requests)?
    };
    for result in accepted {
        match result {
            Ok(Bool::BoolTrue(_)) => {}
            Ok(_) => return Err(MtprotoError::Message("upload part rejected".into())),
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

pub fn staged_input_file(item: &UploadItemDto, staging: &UploadStaging) -> InputFile {
    let name = file_name(item);
    if staging.big {
        InputFile::InputFileBig(InputFileBigConstructor {
            id: staging.file_id,
            parts: staging.parts_total,
            name,
        })
    } else {
        InputFile::InputFile(InputFileConstructor {
            id: staging.file_id,
            parts: staging.parts_total,
            name,
            md5_checksum: String::new(),
        })
    }
}

pub fn is_missing_file_part(err: &MtprotoError) -> bool {
    let MtprotoError::Message(msg) = err else {
        return false;
    };
    msg.contains("FILE_PART")
}

fn read_part(file: &mut File, part_size: usize) -> Result<Vec<u8>, MtprotoError> {
    let mut buf = vec![0_u8; part_size];
    let mut filled = 0usize;
    while filled < buf.len() {
        let n = file
            .read(&mut buf[filled..])
            .map_err(|e| MtprotoError::Message(e.to_string()))?;
        if n == 0 {
            break;
        }
        filled += n;
    }
    if filled == 0 {
        return Err(MtprotoError::Message("upload truncated".into()));
    }
    buf.truncate(filled);
    Ok(buf)
}

fn file_name(item: &UploadItemDto) -> String {
    if !item.file_name.trim().is_empty() {
        return item.file_name.clone();
    }
    Path::new(&item.path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("file")
        .to_string()
}

fn mime_type(item: &UploadItemDto) -> String {
    if !item.mime_type.trim().is_empty() {
        return item.mime_type.clone();
    }
    match item.kind.as_str() {
        "photo" => "image/jpeg".into(),
        "video" => "video/mp4".into(),
        "voice" => voice_mime_type(item),
        _ => "application/octet-stream".into(),
    }
}

fn voice_mime_type(item: &UploadItemDto) -> String {
    let ext = Path::new(&item.path)
        .extension()
        .or_else(|| Path::new(&item.file_name).extension())
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase());
    match ext.as_deref() {
        Some("wav") => "audio/wav".into(),
        _ => "audio/ogg".into(),
    }
}

fn commit_album_media(
    snapshot: &mut Snapshot,
    api_id: i32,
    cached: &CachedPeer,
    uploaded: InputMedia,
    spoiler: bool,
    ttl_seconds: Option<i32>,
) -> Result<InputMedia, MtprotoError> {
    let media: MessageMedia = api_invoke::invoke_api(
        snapshot,
        api_id,
        MessagesUploadMediaRequest {
            flags: 0,
            business_connection_id: None,
            peer: Box::new(input_peer_from_cached(cached)),
            media: Box::new(uploaded),
        },
    )?;
    committed_album_media(&media, spoiler, ttl_seconds)
}

/// uploadMedia returns plain media; sendMultiMedia needs spoiler/ttl set again.
fn committed_album_media(
    media: &MessageMedia,
    spoiler: bool,
    ttl_seconds: Option<i32>,
) -> Result<InputMedia, MtprotoError> {
    let mut committed = match media {
        MessageMedia::MessageMediaPhoto(p) => {
            let Some(Photo::Photo(ph)) = p.photo.as_ref().map(|inner| inner.as_ref()) else {
                return Err(MtprotoError::Message("MEDIA_INVALID".into()));
            };
            InputMedia::InputMediaPhoto(InputMediaPhotoConstructor {
                flags: 0,
                spoiler: None,
                live_photo: None,
                id: Box::new(InputPhoto::InputPhoto(InputPhotoConstructor {
                    id: ph.id,
                    access_hash: ph.access_hash,
                    file_reference: ph.file_reference.clone(),
                })),
                ttl_seconds: None,
                video: None,
            })
        }
        MessageMedia::MessageMediaDocument(d) => {
            let Some(Document::Document(doc)) = d.document.as_ref().map(|inner| inner.as_ref())
            else {
                return Err(MtprotoError::Message("MEDIA_INVALID".into()));
            };
            InputMedia::InputMediaDocument(InputMediaDocumentConstructor {
                flags: 0,
                spoiler: None,
                id: Box::new(InputDocument::InputDocument(InputDocumentConstructor {
                    id: doc.id,
                    access_hash: doc.access_hash,
                    file_reference: doc.file_reference.clone(),
                })),
                video_cover: None,
                video_timestamp: None,
                ttl_seconds: None,
                query: None,
            })
        }
        _ => return Err(MtprotoError::Message("MEDIA_INVALID".into())),
    };
    apply_spoiler_ttl(&mut committed, spoiler, ttl_seconds)?;
    Ok(committed)
}

pub fn replacement_media_request(
    peers: &HashMap<i64, CachedPeer>,
    chat_id: i64,
    message_id: i32,
    original_kind: &str,
    item: &UploadItemDto,
    file: InputFile,
    spoiler: bool,
    ttl_seconds: Option<i32>,
    invert_media: bool,
) -> Result<MessagesEditMessageRequest, MtprotoError> {
    if message_id <= 0
        || !matches!(original_kind, "photo" | "video" | "document")
        || item.kind != original_kind
        || !item.caption.is_empty()
        || item.entities_json.is_some()
    {
        return Err(MtprotoError::Message("invalid media replacement".into()));
    }
    // The explicit spoiler/ttl arguments win over whatever the item carries.
    let mut plain = item.clone();
    plain.spoiler = false;
    plain.ttl_seconds = None;
    let mut media = input_media(&plain, file)?;
    apply_spoiler_ttl(&mut media, spoiler, ttl_seconds)?;
    Ok(MessagesEditMessageRequest {
        flags: MessagesEditMessageRequest::MEDIA_FLAG
            | if invert_media {
                MessagesEditMessageRequest::INVERT_MEDIA_FLAG
            } else {
                0
            },
        no_webpage: None,
        invert_media: invert_media.then(|| Box::new(True::True(TrueConstructor {}))),
        peer: Box::new(input_peer_from_cached(peers::require_usable_peer(
            peers, chat_id,
        )?)),
        id: message_id,
        message: None,
        media: Some(Box::new(media)),
        reply_markup: None,
        entities: None,
        schedule_date: None,
        schedule_repeat_period: None,
        quick_reply_shortcut_id: None,
        rich_message: None,
    })
}

/// Self-destruct timers cap at one day.
const MAX_TTL_SECONDS: i32 = 86_400;

fn validate_ttl_seconds(ttl_seconds: Option<i32>) -> Result<(), MtprotoError> {
    if ttl_seconds.is_some_and(|ttl| ttl <= 0 || ttl > MAX_TTL_SECONDS) {
        return Err(MtprotoError::Message("invalid ttl_seconds".into()));
    }
    Ok(())
}

fn true_flag(value: bool) -> Option<Box<True>> {
    value.then(|| Box::new(True::True(TrueConstructor {})))
}

fn set_spoiler_ttl_flags(
    flags: &mut u32,
    spoiler_flag: u32,
    ttl_flag: u32,
    spoiler: bool,
    ttl: bool,
) {
    *flags &= !(spoiler_flag | ttl_flag);
    if spoiler {
        *flags |= spoiler_flag;
    }
    if ttl {
        *flags |= ttl_flag;
    }
}

fn apply_spoiler_ttl(
    media: &mut InputMedia,
    spoiler: bool,
    ttl_seconds: Option<i32>,
) -> Result<(), MtprotoError> {
    validate_ttl_seconds(ttl_seconds)?;
    match media {
        InputMedia::InputMediaUploadedPhoto(photo) => {
            photo.spoiler = true_flag(spoiler);
            photo.ttl_seconds = ttl_seconds;
            set_spoiler_ttl_flags(
                &mut photo.flags,
                InputMediaUploadedPhotoConstructor::SPOILER_FLAG,
                InputMediaUploadedPhotoConstructor::TTL_SECONDS_FLAG,
                spoiler,
                ttl_seconds.is_some(),
            );
        }
        InputMedia::InputMediaPhoto(photo) => {
            photo.spoiler = true_flag(spoiler);
            photo.ttl_seconds = ttl_seconds;
            set_spoiler_ttl_flags(
                &mut photo.flags,
                InputMediaPhotoConstructor::SPOILER_FLAG,
                InputMediaPhotoConstructor::TTL_SECONDS_FLAG,
                spoiler,
                ttl_seconds.is_some(),
            );
        }
        InputMedia::InputMediaUploadedDocument(document) => {
            document.spoiler = true_flag(spoiler);
            document.ttl_seconds = ttl_seconds;
            set_spoiler_ttl_flags(
                &mut document.flags,
                InputMediaUploadedDocumentConstructor::SPOILER_FLAG,
                InputMediaUploadedDocumentConstructor::TTL_SECONDS_FLAG,
                spoiler,
                ttl_seconds.is_some(),
            );
        }
        InputMedia::InputMediaDocument(document) => {
            document.spoiler = true_flag(spoiler);
            document.ttl_seconds = ttl_seconds;
            set_spoiler_ttl_flags(
                &mut document.flags,
                InputMediaDocumentConstructor::SPOILER_FLAG,
                InputMediaDocumentConstructor::TTL_SECONDS_FLAG,
                spoiler,
                ttl_seconds.is_some(),
            );
        }
        _ => {
            return Err(MtprotoError::Message(
                "spoiler and ttl are not supported for this media".into(),
            ));
        }
    }
    Ok(())
}

pub fn input_media(item: &UploadItemDto, file: InputFile) -> Result<InputMedia, MtprotoError> {
    validate_ttl_seconds(item.ttl_seconds)?;
    if item.kind == "voice" && (item.spoiler || item.ttl_seconds.is_some()) {
        return Err(MtprotoError::Message(
            "spoiler and ttl are not supported for voice".into(),
        ));
    }
    let mut media = match item.kind.as_str() {
        "photo" => InputMedia::InputMediaUploadedPhoto(InputMediaUploadedPhotoConstructor {
            flags: 0,
            spoiler: None,
            live_photo: None,
            file: Box::new(file),
            stickers: None,
            ttl_seconds: None,
            video: None,
        }),
        "video" | "voice" => uploaded_document(item, file, false, None),
        "document" => uploaded_document(item, file, true, None),
        other => {
            return Err(MtprotoError::Message(format!(
                "unsupported upload kind {other}"
            )));
        }
    };
    apply_spoiler_ttl(&mut media, item.spoiler, item.ttl_seconds)?;
    Ok(media)
}

const MAX_WAV_WAVEFORM_BYTES: u64 = 64 * 1024 * 1024;
const VOICE_WAVEFORM_SAMPLES: usize = 100;

/// Pack normalized amplitudes (`0.0..=1.0`) into Telegram's 5-bit little-endian waveform bitstream.
pub fn pack_5bit_waveform(amplitudes: &[f32]) -> Vec<u8> {
    if amplitudes.is_empty() {
        return Vec::new();
    }
    let total_bits = amplitudes.len() * 5;
    let mut out = vec![0_u8; total_bits.div_ceil(8)];
    for (idx, &amp) in amplitudes.iter().enumerate() {
        let clamped = if amp.is_finite() {
            amp.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let level = u16::from((clamped * 31.0).round().clamp(0.0, 31.0) as u8);
        let bit_offset = idx * 5;
        let byte_idx = bit_offset / 8;
        let bit_shift = bit_offset % 8;
        out[byte_idx] |= ((level << bit_shift) & 0xFF) as u8;
        let high = (level << bit_shift) >> 8;
        if high != 0 && byte_idx + 1 < out.len() {
            out[byte_idx + 1] |= high as u8;
        }
    }
    out
}

fn wav_voice_metadata(path: &Path) -> Option<(Option<Vec<u8>>, Option<i32>)> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() < 44 || meta.len() > MAX_WAV_WAVEFORM_BYTES {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    parse_wav_waveform_and_duration(&bytes)
}

fn parse_wav_waveform_and_duration(bytes: &[u8]) -> Option<(Option<Vec<u8>>, Option<i32>)> {
    if bytes.len() < 44 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return None;
    }
    let mut offset = 12usize;
    let mut fmt_info: Option<(u16, u16, u32, u16, u16)> = None;
    let mut data_slice: Option<&[u8]> = None;

    while offset + 8 <= bytes.len() {
        let chunk_id = &bytes[offset..offset + 4];
        let chunk_len = u32::from_le_bytes([
            bytes[offset + 4],
            bytes[offset + 5],
            bytes[offset + 6],
            bytes[offset + 7],
        ]) as usize;
        let payload_start = offset + 8;
        let payload_end = payload_start.checked_add(chunk_len)?;
        if payload_end > bytes.len() {
            return None;
        }
        let payload = &bytes[payload_start..payload_end];
        if chunk_id == b"fmt " {
            if payload.len() < 16 {
                return None;
            }
            let audio_format = u16::from_le_bytes([payload[0], payload[1]]);
            let channels = u16::from_le_bytes([payload[2], payload[3]]);
            let sample_rate = u32::from_le_bytes([payload[4], payload[5], payload[6], payload[7]]);
            let block_align = u16::from_le_bytes([payload[12], payload[13]]);
            let bits_per_sample = u16::from_le_bytes([payload[14], payload[15]]);
            let valid_pcm = audio_format == 1 && matches!(bits_per_sample, 8 | 16 | 24 | 32);
            let valid_float = audio_format == 3 && bits_per_sample == 32;
            let expected_align = channels.saturating_mul(bits_per_sample / 8);
            if (!valid_pcm && !valid_float)
                || channels == 0
                || channels > 8
                || !(1000..=384_000).contains(&sample_rate)
                || block_align == 0
                || block_align != expected_align
            {
                return None;
            }
            fmt_info = Some((
                audio_format,
                channels,
                sample_rate,
                block_align,
                bits_per_sample,
            ));
        } else if chunk_id == b"data" {
            data_slice = Some(payload);
        }
        let padded_len = chunk_len.saturating_add(chunk_len & 1);
        offset = payload_start.checked_add(padded_len)?;
    }

    let (audio_format, channels, sample_rate, block_align, bits_per_sample) = fmt_info?;
    let pcm_bytes = data_slice.filter(|d| !d.is_empty())?;
    let align = usize::from(block_align);
    let total_frames = pcm_bytes.len() / align;
    if total_frames == 0 {
        return None;
    }
    let duration_secs = ((total_frames as f64 / f64::from(sample_rate)).round() as i32).max(1);
    let bar_count = total_frames.min(VOICE_WAVEFORM_SAMPLES);
    let bytes_per_sample = usize::from(bits_per_sample / 8);
    let ch_count = usize::from(channels);
    let stride = (total_frames / 4096).max(1);

    let mut mono = Vec::with_capacity((total_frames / stride).max(1));
    let mut frame_idx = 0usize;
    while frame_idx < total_frames {
        let frame = &pcm_bytes[frame_idx * align..(frame_idx + 1) * align];
        let mut sum = 0.0f32;
        for ch in 0..ch_count {
            let off = ch * bytes_per_sample;
            let amp = match (audio_format, bits_per_sample) {
                (1, 8) => (f32::from(frame[off]) - 128.0) / 128.0,
                (1, 16) => f32::from(i16::from_le_bytes([frame[off], frame[off + 1]])) / 32768.0,
                (1, 24) => {
                    let b0 = i32::from(frame[off]);
                    let b1 = i32::from(frame[off + 1]) << 8;
                    let b2 = i32::from(frame[off + 2] as i8) << 16;
                    (b0 | b1 | b2) as f32 / 8_388_608.0
                }
                (1, 32) => {
                    let s = i32::from_le_bytes([
                        frame[off],
                        frame[off + 1],
                        frame[off + 2],
                        frame[off + 3],
                    ]);
                    (s as f64 / 2_147_483_648.0) as f32
                }
                (3, 32) => {
                    let s = f32::from_le_bytes([
                        frame[off],
                        frame[off + 1],
                        frame[off + 2],
                        frame[off + 3],
                    ]);
                    if s.is_finite() {
                        s.clamp(-1.0, 1.0)
                    } else {
                        0.0
                    }
                }
                _ => 0.0,
            };
            sum += amp.abs();
        }
        mono.push(sum / ch_count as f32);
        frame_idx += stride;
    }

    let max_amp = mono.iter().copied().fold(0.0f32, f32::max);
    let n = mono.len();
    let bars: Vec<f32> = (0..bar_count)
        .map(|bar| {
            let start = (bar * n) / bar_count;
            let end = (((bar + 1) * n) / bar_count).max(start + 1).min(n);
            let peak = mono[start..end].iter().copied().fold(0.0f32, f32::max);
            if max_amp > 0.0 {
                (peak / max_amp).clamp(0.0, 1.0)
            } else {
                0.0
            }
        })
        .collect();
    Some((Some(pack_5bit_waveform(&bars)), Some(duration_secs)))
}

fn uploaded_document(
    item: &UploadItemDto,
    file: InputFile,
    force_file: bool,
    voice_waveform: Option<&[u8]>,
) -> InputMedia {
    let mut attributes = vec![Box::new(DocumentAttribute::DocumentAttributeFilename(
        DocumentAttributeFilenameConstructor {
            file_name: file_name(item),
        },
    ))];
    if item.kind == "video" {
        let streaming = Box::new(True::True(TrueConstructor {}));
        attributes.push(Box::new(DocumentAttribute::DocumentAttributeVideo(
            DocumentAttributeVideoConstructor {
                flags: DocumentAttributeVideoConstructor::SUPPORTS_STREAMING_FLAG,
                round_message: None,
                supports_streaming: Some(streaming),
                nosound: None,
                duration: f64::from(item.duration.max(0)),
                w: item.width.max(0),
                h: item.height.max(0),
                preload_prefix_size: None,
                video_start_ts: None,
                video_codec: None,
            },
        )));
    } else if item.kind == "voice" {
        let (waveform, wav_duration) = match voice_waveform {
            Some(waveform) => (Some(waveform.to_vec()), None),
            None => wav_voice_metadata(Path::new(&item.path)).unwrap_or((None, None)),
        };
        let duration = if item.duration > 0 {
            item.duration
        } else {
            wav_duration.unwrap_or(0)
        };
        let mut flags = DocumentAttributeAudioConstructor::VOICE_FLAG;
        if waveform.is_some() {
            flags |= DocumentAttributeAudioConstructor::WAVEFORM_FLAG;
        }
        attributes.push(Box::new(DocumentAttribute::DocumentAttributeAudio(
            DocumentAttributeAudioConstructor {
                flags,
                voice: Some(Box::new(True::True(TrueConstructor {}))),
                duration,
                title: None,
                performer: None,
                waveform,
            },
        )));
    }
    let force = if force_file {
        Some(Box::new(True::True(TrueConstructor {})))
    } else {
        None
    };
    InputMedia::InputMediaUploadedDocument(InputMediaUploadedDocumentConstructor {
        flags: if force_file {
            InputMediaUploadedDocumentConstructor::FORCE_FILE_FLAG
        } else {
            0
        },
        nosound_video: None,
        force_file: force,
        spoiler: None,
        file: Box::new(file),
        thumb: None,
        mime_type: mime_type(item),
        attributes: Box::new(Vector::Vector(VectorConstructor {
            field_0: attributes.len() as u32,
            field_1: attributes,
        })),
        stickers: None,
        video_cover: None,
        video_timestamp: None,
        ttl_seconds: None,
    })
}

#[cfg(test)]
#[path = "../tests/unit/upload_rpc_tests.rs"]
mod tests;
